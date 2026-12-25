// GUI subsystem: launch straight into the window without a console. Excluded
// from test builds so the test harness still prints to the terminal.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

slint::include_modules!();

use pixeltorrent::applock;
use pixeltorrent::backup;
mod automation_ui;
mod calendar_ui;
#[cfg(test)]
mod window_tests;

use pixeltorrent::add_flow::{
    self, AddChoices, AddDestination, AddItem, AddQueue, FileDialogKind, FileDialogState,
    PendingSource,
};
use pixeltorrent::automation::{self, Automation};
use pixeltorrent::autorun;
use pixeltorrent::blocklist;
use pixeltorrent::commands::QbPreviewRow;
use pixeltorrent::commands::{self, CmdError, Selection, SortField, StatusCounts, StatusFilter};
use pixeltorrent::decisions::{self, DecisionRecord};
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, Job, JobState};
use pixeltorrent::following;
use pixeltorrent::geoip;
use pixeltorrent::instance;
use pixeltorrent::lockcheck::{self, Lock, Tracked};
use pixeltorrent::logging;
use pixeltorrent::net;
use pixeltorrent::peersession::{own_dht_file, ListedFile, PeerSession, SessionConfig, Source};
use pixeltorrent::quiet;
use pixeltorrent::reattach::{self, Action};
use pixeltorrent::release;
use pixeltorrent::rss::{self, AppHttp, NewLink, RealHttp};
use pixeltorrent::rules::{self, DownloadRule, FacetFilter, SimpleFacets};
use pixeltorrent::series::{record_episode, FollowStart, JobAction};
use pixeltorrent::series_poll;
use pixeltorrent::settings_search;
use pixeltorrent::stats;
use pixeltorrent::store::{CachedEntry, ContentLayout, Feed, Settings, Store, UiPrefs};
use pixeltorrent::tags::Tags;
use pixeltorrent::trackers;
use pixeltorrent::vpn::{self, Resolution, VpnEvent};
mod platform;
#[cfg(unix)]
use pixeltorrent::desktop;
#[cfg(windows)]
use pixeltorrent::{tray, winreg as desktop};
use platform::data_dir;
use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Lock order everywhere: engine, then store, then the leaf state locks
// (files, add, add_window, files_window, main_window, view, selected,
// pending_remove).
// A leaf is never held while another lock is taken (debug builds panic, see
// `lockcheck`), and never hold any lock across a network fetch or a magnet
// metadata resolve. Background magnet resolves run on cloned PeerSession
// handles and report back through the worker's event channel.
struct Shared {
    engine: Mutex<Engine<PeerSession>>,
    store: Mutex<Store>,
    /// Clone of the engine's session: resolves metadata off the engine lock.
    backend: PeerSession,
    /// Used by the worker (and its fetch threads) only, never on the UI thread.
    http: Arc<RealHttp>,
    /// For .torrent files; see `rss::AppHttp`.
    torrent_http: Arc<RealHttp>,
    /// Sends UI requests (hit download) to the worker loop.
    requests: Mutex<Option<Sender<WorkerRequest>>>,
    files: Mutex<Option<FileDialogState>>,
    files_window: Mutex<Option<slint::Weak<FilesWindow>>>,
    main_window: Mutex<Option<slint::Weak<Main>>>,
    add: Mutex<AddQueue>,
    add_window: Mutex<Option<slint::Weak<AddWindow>>>,
    /// Set when the library was turned on or moved; the worker fills it.
    library_backfill: AtomicBool,
    /// Calendar tab view state; leaf lock.
    calendar: calendar_ui::State,
    /// Speed group chosen at add time, by torrent id; applied on the next tick.
    pending_groups: Mutex<automation::GroupQueue>,
    view: Mutex<ViewState>,
    selected: Mutex<Selection>,
    /// Jobs waiting for confirmation in the shared removal dialog.
    pending_remove: Mutex<Vec<commands::ChosenJob>>,
    /// Every thread that deletes files holds a clone until its result is saved.
    removing: Arc<()>,
    /// Answers later launches; leaf lock.
    instance: Mutex<Option<instance::Guard>>,
    /// What launches brought and the UI thread did not get to yet.
    launched: Mutex<Vec<instance::LaunchItem>>,
    /// Cached tags.json contents; updated on every tag mutation.
    tags: Mutex<Tags>,
    refresh: Mutex<commands::RefreshStatus>,
    /// Messages for when the window is on screen again; leaf lock.
    held: Mutex<commands::HeldMessages>,
    /// Lifetime stats tracker; leaf lock, never held with engine or store.
    stats: Mutex<stats::StatsTracker>,
    /// Episodes-dialog load token sequence; leaf lock.
    dialog_guard: Mutex<pixeltorrent::missing::DialogGuard>,
    #[cfg(windows)]
    /// Tray icon (notices and "keep running in the tray"); leaf lock.
    tray: Mutex<Option<tray::Tray>>,
    /// Mirror of the "keep running in the tray" setting for window events.
    to_tray: AtomicBool,
    /// Window focus state and when it last changed, for tray-click toggling.
    focused: AtomicBool,
    focus_changed_ms: AtomicU64,
    /// Cached automation.json; leaf lock, updated on every save.
    automation: Mutex<Automation>,
    /// Preset change awaiting confirmation in the manager; leaf lock.
    qp_pending: Mutex<Option<pixeltorrent::quality_presets::PendingPresetChange>>,
    /// Repair awaiting confirmation in the manager; leaf lock.
    qp_repair_pending: Mutex<Option<pixeltorrent::quality_presets::PendingRepair>>,
    /// App lock; atomics, never held across work.
    gate: applock::Gate,
    /// A PIN is being hashed, or a wrong one waits.
    unlock_busy: AtomicBool,
    lock_failures: AtomicU32,
    /// `false` while the VPN kill switch holds the network back.
    vpn_gate: Arc<AtomicBool>,
    /// (only with VPN, adapter, pause feeds) this run started with.
    vpn_applied: (bool, String, bool),
    /// The monitor asks for a restart; the worker does it when nothing moves.
    vpn_restart: vpn::PendingRestart,
    /// Start again after quitting, and whether without a window.
    restart: AtomicBool,
    restart_minimized: AtomicBool,
}

impl Shared {
    fn is_locked(&self) -> bool {
        self.gate.is_locked()
    }
}

/// Live torrent-table view: persisted preferences plus the transient name
/// filter typed in the control bar.
#[derive(Clone)]
struct ViewState {
    prefs: UiPrefs,
    filter: String,
    /// Torrent tag picked in the sidebar; empty shows every torrent.
    tag: String,
}

enum WorkerRequest {
    FetchHit {
        link: String,
        layout: ContentLayout,
    },
    /// The manual refresh to answer, if the user asked.
    PollFeeds(Option<u64>),
}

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
        layout: ContentLayout,
    },
}

/// Metadata prefetch state for one queued job without a backend handle.
#[derive(Default)]
struct JobTry {
    inflight: bool,
    next_tick: u64,
    fails: u32,
}

fn prio_label(p: u8) -> &'static str {
    match p {
        2 => "H",
        0 => "L",
        _ => "N",
    }
}

#[track_caller]
fn lock_engine(shared: &Arc<Shared>) -> Tracked<'_, Engine<PeerSession>> {
    lockcheck::lock(Lock::Engine, &shared.engine)
}

#[track_caller]
fn lock_store(shared: &Arc<Shared>) -> Tracked<'_, Store> {
    lockcheck::lock(Lock::Store, &shared.store)
}

/// A job's current folder, known video files, and completion time when done,
/// for its history record.
fn history_snapshot(engine: &Engine<PeerSession>, id: &str) -> (String, Vec<String>, Option<u64>) {
    let content_dir = engine.content_dir(id);
    let rel_files: Vec<String> = engine
        .file_list(id)
        .ok()
        .flatten()
        .map(|list| list.into_iter().map(|f| f.path).collect())
        .unwrap_or_default();
    let video_files = pixeltorrent::history::video_file_paths(&content_dir, &rel_files);
    let completed_at = engine
        .details(id)
        .ok()
        .filter(|d| d.job.is_finished())
        .and_then(|d| d.completed_at);
    (
        content_dir.to_string_lossy().into_owned(),
        video_files,
        completed_at,
    )
}

#[track_caller]
fn lock_requests(shared: &Arc<Shared>) -> Tracked<'_, Option<Sender<WorkerRequest>>> {
    lockcheck::lock(Lock::Requests, &shared.requests)
}

fn fatal(msg: String) -> ! {
    log::error!("fatal: {msg}");
    eprintln!("pixeltorrent: {msg}");
    error_box("PixelTorrent cannot start", &msg);
    std::process::exit(1);
}

/// Waits until it is closed.
fn error_box(title: &str, msg: &str) {
    // Nobody may be there to close it in a test or a screenshot run.
    if cfg!(test) || instance::parse_args(std::env::args().skip(1)).screenshots {
        return;
    }
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(msg)
        .show();
}

fn report_error(window: &Main, context: &str, message: impl std::fmt::Display) {
    log::error!("{context}: {message}");
    window.set_status(format!("{context}: {message}").into());
}

fn report_cmd_error(window: &Main, context: &str, error: &CmdError) {
    log::error!("{context}: [{}] {}", error.code, error.message);
    window.set_status(error.message.clone().into());
}

/// Like `report_cmd_error`, but the status line keeps its context prefix.
fn report_cmd_error_prefixed(window: &Main, context: &str, error: &CmdError) {
    log::error!("{context}: [{}] {}", error.code, error.message);
    window.set_status(format!("{context}: {}", error.message).into());
}

fn log_worker_notice(message: &str) {
    if message.starts_with("trackers: refreshed")
        || message.starts_with("moved ")
        || message.starts_with("watch folder: added")
    {
        log::info!("worker: {message}");
    } else {
        log::warn!("worker: {message}");
    }
}

fn fmt_size(bytes: u64) -> String {
    const GB: u64 = 1_073_741_824;
    const MB: u64 = 1_048_576;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= 1024 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn fmt_speed(bytes_per_sec: u64) -> String {
    commands::format_speed(bytes_per_sec)
}

fn fmt_eta(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

fn state_text(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Active => "active",
        JobState::Checking => "checking",
        JobState::Paused => "paused",
        JobState::Done => "done",
        JobState::Error => "error",
        JobState::Missing => "missing files",
        JobState::PartlyMissing => "partly missing",
    }
}

fn job_row(job: &Job, tags: &Tags, selected: bool) -> JobRow {
    let job_tags = tags.tags_for(&job.id);
    let mut parts: Vec<String> = Vec::new();
    if job.size_bytes > 0 {
        parts.push(fmt_size(job.size_bytes));
    }
    if job.state == JobState::Active {
        parts.push(format!("↓ {}", fmt_speed(job.down_speed)));
        parts.push(format!("↑ {}", fmt_speed(job.up_speed)));
        parts.push(format!("{} peers", job.peers));
        if let Some(eta) = job.eta_secs {
            parts.push(format!("ETA {}", fmt_eta(eta)));
        }
    }
    if let Some(e) = &job.error {
        parts.push(e.clone());
    }
    if !job_tags.is_empty() {
        parts.push(job_tags.join(", "));
    }
    let info = if parts.is_empty() {
        state_text(&job.state).to_owned()
    } else {
        parts.join(" · ")
    };
    let active = job.state == JobState::Active;
    let size_text = if job.size_bytes > 0 {
        fmt_size(job.size_bytes)
    } else {
        "—".to_owned()
    };
    let down_text = if active {
        fmt_speed(job.down_speed)
    } else {
        "—".to_owned()
    };
    let up_text = if active {
        fmt_speed(job.up_speed)
    } else {
        "—".to_owned()
    };
    let peers_text = if active {
        job.peers.to_string()
    } else {
        "—".to_owned()
    };
    let eta_text = if active {
        job.eta_secs.map(fmt_eta).unwrap_or_else(|| "—".to_owned())
    } else {
        "—".to_owned()
    };
    let ratio_text = if job.size_bytes > 0 {
        format!("{:.2}", job.ratio)
    } else {
        "—".to_owned()
    };
    // The episode label is drawn on its own, so a long title cannot cut it off.
    // `display_name` puts two spaces before it; a name it left alone may hold
    // two spaces of its own.
    let name = release::display_name(&job.name);
    let (title, episode) = match name.rsplit_once("  ") {
        Some((title, episode)) if name != job.name => (title, episode),
        _ => (name.as_str(), ""),
    };
    JobRow {
        id: job.id.clone().into(),
        title: title.into(),
        episode: episode.into(),
        name: name.as_str().into(),
        state: state_text(&job.state).into(),
        is_paused: job.is_user_paused(),
        progress: (job.progress / 100.0).clamp(0.0, 1.0),
        progress_text: format!("{:.1}%", job.progress).into(),
        info: info.into(),
        size_text: size_text.into(),
        down_text: down_text.into(),
        up_text: up_text.into(),
        peers_text: peers_text.into(),
        eta_text: eta_text.into(),
        ratio_text: ratio_text.into(),
        added_text: detail_date(Some(job.added_at)).into(),
        tags_text: job_tags.join(", ").into(),
        selected,
    }
}

fn summary_text(jobs: &[Job], reduced: bool) -> String {
    let down: u64 = jobs
        .iter()
        .filter(|j| j.state == JobState::Active)
        .map(|j| j.down_speed)
        .sum();
    let up: u64 = jobs
        .iter()
        .filter(|j| j.state == JobState::Active)
        .map(|j| j.up_speed)
        .sum();
    let active = jobs.iter().filter(|j| j.state == JobState::Active).count();
    let base = format!(
        "↓ {} · ↑ {} · {} active",
        fmt_speed(down),
        fmt_speed(up),
        active
    );
    if reduced {
        format!("Reduced · {base}")
    } else {
        base
    }
}

/// Show `rows`. Rows stay in place when they can, so a refresh between press
/// and release does not swallow a click.
fn show_jobs(window: &Main, rows: Vec<JobRow>) {
    if let Some(model) = changed_model(window.get_jobs(), rows) {
        window.set_jobs(model);
    }
}

/// Job rows; `selected` marks rows in the current selection.
fn job_rows(jobs: &[Job], tags: &Tags, selection: &[String]) -> Vec<JobRow> {
    jobs.iter()
        .map(|j| job_row(j, tags, selection.contains(&j.id)))
        .collect()
}

/// Snapshot the view state without holding the lock past the clone.
fn view_snapshot(shared: &Arc<Shared>) -> ViewState {
    lock_view(shared).clone()
}

#[cfg(unix)]
thread_local! {
    static TRAY: RefCell<Option<DesktopTray>> = const { RefCell::new(None) };
}

#[cfg(unix)]
fn update_tray(tooltip: &str, paused: bool, locked: bool) {
    TRAY.with_borrow(|tray| {
        if let Some(tray) = tray {
            tray.set_status_tip(tooltip.into());
            tray.set_paused(paused);
            tray.set_locked(locked);
        }
    });
}

#[cfg(windows)]
fn update_tray(tooltip: &str, paused: bool, locked: bool) {
    tray::set_all_paused(paused, locked);
    tray::set_tooltip(tooltip);
}

fn update_tray_status(tooltip: &str, paused: bool) {
    update_tray(tooltip, paused, false);
}

fn lock_tray() {
    update_tray(commands::TRAY_TOOLTIP_LOCKED, false, true);
}

/// Keep only selected ids still shown, and keep details tied to one selection.
fn prune_selection(shared: &Arc<Shared>, shown_ids: &[String]) -> Selection {
    let mut sel = lock_selected(shared);
    sel.prune(shown_ids);
    sel.clone()
}

/// Filter/sort `jobs` for the table and push every view-dependent property to
/// the Slint window. Callers hold the engine lock; no store lock is held.
fn apply_view(
    window: &Main,
    shared: &Arc<Shared>,
    jobs: &[Job],
    view: &ViewState,
    tags: &Tags,
    reduced: bool,
) -> Selection {
    let counts: StatusCounts = commands::status_counts(jobs);
    let status = StatusFilter::from_key(&view.prefs.status_filter);
    let sort = SortField::from_key(&view.prefs.sort_by);
    let filtered = commands::query_jobs(jobs, &view.filter, status, sort, view.prefs.sort_desc);
    let filtered = commands::jobs_with_tag(filtered, tags, &view.tag);
    let shown: Vec<String> = filtered.iter().map(|j| j.id.clone()).collect();
    let selection = prune_selection(shared, &shown);
    show_jobs(window, job_rows(&filtered, tags, &selection.ids));
    window.set_selected_count(selection.ids.len() as i32);
    set_tag_filter_rows(window, jobs, tags, &view.tag);
    window.set_summary_text(summary_text(jobs, reduced).into());

    window.set_count_all(counts.all as i32);
    window.set_count_downloading(counts.downloading as i32);
    window.set_count_paused(counts.paused as i32);
    window.set_count_seeding(counts.seeding as i32);
    window.set_count_finished(counts.finished as i32);
    window.set_count_attention(counts.attention as i32);

    window.set_compact_view(view.prefs.compact_view);
    window.set_status_filter(status.as_key().into());
    window.set_sort_by(view.prefs.sort_by.clone().into());
    window.set_sort_desc(view.prefs.sort_desc);
    window.set_show_status(view.prefs.show_status);
    window.set_show_size(view.prefs.show_size);
    window.set_show_progress(view.prefs.show_progress);
    window.set_show_down(view.prefs.show_down);
    window.set_show_up(view.prefs.show_up);
    window.set_show_peers(view.prefs.show_peers);
    window.set_show_eta(view.prefs.show_eta);
    window.set_show_ratio(view.prefs.show_ratio);
    window.set_show_added(view.prefs.show_added);

    let mut offset = 10.0;
    let mut after_name = false;
    let columns: Vec<_> = commands::visible_columns(&view.prefs)
        .into_iter()
        .map(|(key, label, width)| {
            let column = TorrentColumn {
                key: key.into(),
                label: label.into(),
                fixed_width: width as f32,
                fixed_offset: offset,
                after_name,
            };
            offset += column.fixed_width + 6.0;
            after_name |= key == "name";
            column
        })
        .collect();
    window.set_torrent_columns_fixed(offset + 4.0); // Last gap (6) becomes right padding (10).
    if !window
        .get_torrent_columns()
        .iter()
        .eq(columns.iter().cloned())
    {
        window.set_torrent_columns(ModelRc::new(VecModel::from(columns)));
    }

    update_tray_status(
        &commands::tray_tooltip(jobs),
        commands::all_jobs_paused(jobs),
    );

    let selected_paused = !selection.ids.is_empty()
        && selection.ids.iter().all(|id| {
            jobs.iter()
                .find(|j| &j.id == id)
                .is_some_and(|j| j.is_user_paused())
        });
    window.set_selected_paused(selected_paused);
    selection
}

/// Rows that changed are updated in place, so a list that is being scrolled is
/// not rebuilt on every tick. `None` means the current model was kept.
fn changed_model<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    rows: Vec<T>,
) -> Option<ModelRc<T>> {
    if current.row_count() != rows.len() {
        return Some(ModelRc::new(Rc::new(VecModel::from(rows))));
    }
    for (i, row) in rows.into_iter().enumerate() {
        if current.row_data(i).as_ref() != Some(&row) {
            current.set_row_data(i, row);
        }
    }
    None
}

/// Sidebar tag list with how many torrents carry each.
fn set_tag_filter_rows(window: &Main, jobs: &[Job], tags: &Tags, active: &str) {
    let rows: Vec<TagCount> = tags
        .names
        .iter()
        .map(|name| TagCount {
            name: name.into(),
            count: jobs
                .iter()
                .filter(|j| tags.is_assigned(&j.id, name))
                .count()
                .to_string()
                .into(),
        })
        .collect();
    window.set_tag_counts(ModelRc::new(Rc::new(VecModel::from(rows))));
    window.set_tag_filter(active.into());
}

/// Sort the selected feed (or all feeds) into shows for the Following tab.
fn refresh_shows(window: &Main, store: &Store) {
    let selected = window.get_selected_feed_id().to_string();
    let feeds = store.load_feeds().unwrap_or_default();
    let series = store.load_series().unwrap_or_default();
    let picks = store.load_picks().unwrap_or_default();
    let tags = store.load_tags().unwrap_or_default();
    let needle = window.get_show_query().to_string().to_lowercase();
    let view = window.get_feed_view();
    let mut cards = Vec::new();
    let mut loose = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let (mut followed, mut total) = (0i32, 0i32);
    for feed in &feeds {
        let all = selected.is_empty() || selected == "all" || selected == "unread";
        if !all && feed.id != selected {
            continue;
        }
        let entries = store.load_entry_cache(&feed.id).unwrap_or_default();
        let grouped = following::group_shows(&entries, &series, &feed.url, &picks);
        for show in grouped.shows {
            total += 1;
            followed += i32::from(show.followed);
            names.insert(show.title.clone());
            if (view == 0 && !show.followed) || !show.title.to_lowercase().contains(&needle) {
                continue;
            }
            let mut detail = if show.items == 0 {
                "Not in the feed right now.".to_owned()
            } else {
                format!(
                    "{} in this feed.",
                    following::episode_summary(&show.episodes)
                )
            };
            if show.followed {
                let quality = series
                    .iter()
                    .find(|s| show.series_id.as_deref() == Some(s.id.as_str()))
                    .map_or("", |s| s.profile.max_resolution.as_str());
                detail += &format!(
                    " {}. New episodes download on their own.",
                    following::quality_label(quality)
                );
            }
            cards.push(ShowCard {
                feed_id: feed.id.clone().into(),
                tags: tags
                    .tags_for(&following::show_tag_id(&show.key))
                    .join(", ")
                    .into(),
                key: show.key.into(),
                title: show.title.into(),
                detail: detail.into(),
                series_id: show.series_id.unwrap_or_default().into(),
                followed: show.followed,
            });
        }
        loose.extend(grouped.unrecognised.into_iter().map(|e| LooseItem {
            feed_id: feed.id.clone().into(),
            title: e.title.into(),
            link: e.link.into(),
        }));
    }
    window.set_following_count(followed);
    window.set_all_shows_count(total);
    window.set_loose_count(loose.len() as i32);
    window.set_show_cards(ModelRc::new(Rc::new(VecModel::from(cards))));
    window.set_loose_items(ModelRc::new(Rc::new(VecModel::from(loose))));
    window.set_show_names(ModelRc::new(Rc::new(VecModel::from(
        names
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))));
}

/// Open the Follow dialog with its first preview. No store lock is held by
/// the caller.
fn open_follow_dialog(
    w: &Main,
    shared: &Arc<Shared>,
    feed_id: SharedString,
    show: SharedString,
    release: SharedString,
    (start, from): (FollowStart, String),
) {
    w.set_follow_feed_id(feed_id);
    let (show_name, release_name) = (show.to_string(), release.to_string());
    w.set_follow_title(show);
    w.set_follow_release(release);
    w.set_follow_start(start.as_str().into());
    w.set_follow_from_episode(from.into());
    let series_id = calendar_ui::follow_context(shared).and_then(|p| p.extra.series_id);
    {
        let store = lock_store(shared);
        let codec =
            following::dialog_codec(&store, &show_name, &release_name, series_id.as_deref());
        w.set_follow_codec(codec.into());
        refresh_follow_preview(w, shared, &store);
    }
    w.set_follow_open(true);
}

/// Bring the Following tab and the RSS Downloader up to date after the
/// calendar changed a followed show.
fn refresh_follow_lists(w: &Main, shared: &Arc<Shared>) {
    let store = lock_store(shared);
    if let Err(e) = update_feed_panel(w, &store) {
        report_error(w, "feeds unreadable", e);
    }
    let _ = refresh_dl_rules(w, &store);
}

/// Parse the Follow dialog's start choice + episode box.
fn follow_options(
    start: &str,
    from: &str,
    codec: &str,
) -> Result<following::FollowOptions, String> {
    // Empty is "No preference"; a saved codec the dialog has no button for
    // is left as it is.
    let codec = match codec.trim() {
        "" => Some(String::new()),
        chosen => following::FOLLOW_CODECS
            .iter()
            .find(|c| c.eq_ignore_ascii_case(chosen))
            .map(|c| (*c).to_owned()),
    };
    let start = FollowStart::from_label(start).unwrap_or(FollowStart::AllCached);
    let from = if start == FollowStart::FromEpisode {
        Some(
            following::parse_episode_start(from)
                .ok_or_else(|| "enter a starting episode like 3 or S01E03".to_owned())?,
        )
    } else {
        None
    };
    Ok(following::FollowOptions { start, from, codec })
}

fn follow_rows(preview: &following::FollowPreview, show: &str) -> Vec<FollowRow> {
    preview
        .rows
        .iter()
        .map(|row| {
            let (status, kind) = if row.will_download {
                ("Download", "download")
            } else if row.waiting {
                ("Waiting", "waiting")
            } else {
                ("Skip", "skip")
            };
            let explanation = decisions::explain_reason(&row.reason, &row.title, None, Some(show));
            let summary = if row.summary.trim().is_empty() {
                explanation
            } else {
                format!("{} · {}", row.summary, explanation)
            };
            FollowRow {
                title: row.title.clone().into(),
                summary: summary.into(),
                status: status.into(),
                kind: kind.into(),
            }
        })
        .collect()
}

/// Recompute the Follow preview for the options currently in the dialog.
fn refresh_follow_preview(w: &Main, shared: &Arc<Shared>, store: &Store) {
    let feed_id = w.get_follow_feed_id().to_string();
    let show = w.get_follow_title().to_string();
    let release = w.get_follow_release().to_string();
    let start = w.get_follow_start().to_string();
    let from = w.get_follow_from_episode().to_string();
    let codec = w.get_follow_codec().to_string();
    let empty = || ModelRc::new(Rc::new(VecModel::from(Vec::<FollowRow>::new())));
    let opts = match follow_options(&start, &from, &codec) {
        Ok(o) => o,
        Err(e) => {
            w.set_follow_preview_summary("".into());
            w.set_follow_preview_error(e.into());
            w.set_follow_preview_rows(empty());
            return;
        }
    };
    let extra = calendar_ui::follow_context(shared)
        .map(|p| p.extra)
        .unwrap_or_default();
    match commands::preview_follow_with(
        store,
        &feed_id,
        &show,
        &release,
        &opts,
        rss::now_unix(),
        &extra,
    ) {
        Ok(preview) => {
            let rows = follow_rows(&preview, &show);
            w.set_follow_preview_summary(preview.summary().into());
            w.set_follow_preview_error("".into());
            w.set_follow_preview_rows(ModelRc::new(Rc::new(VecModel::from(rows))));
        }
        Err(e) => {
            w.set_follow_preview_summary("".into());
            w.set_follow_preview_error(e.message.into());
            w.set_follow_preview_rows(empty());
        }
    }
}

fn release_row(entry: &CachedEntry) -> ReleaseRow {
    ReleaseRow {
        title: entry.title.clone().into(),
        badges: badge_line(&entry.title).into(),
        link: entry.link.clone().into(),
    }
}

/// Run the search the window currently describes and show grouped results.
fn run_search(window: &Main, store: &Store, query: &str) {
    let filter = facet_filter_from_rows(&window.get_search_facets().iter().collect::<Vec<_>>());
    let tag = window.get_search_tag().to_string();
    match commands::search_hits(store, query, &filter, &tag) {
        Ok(hits) => {
            let picks = store.load_picks().unwrap_or_default();
            let groups: Vec<ResultGroup> = following::search_groups(&hits, &picks)
                .into_iter()
                .filter_map(|g| {
                    let (best, others) = g.releases.split_first()?;
                    Some(ResultGroup {
                        heading: g.heading.into(),
                        count_text: format!("{} releases found", g.releases.len()).into(),
                        reason: following::pick_reason(&best.title, g.releases.len()).into(),
                        best: release_row(best),
                        others: ModelRc::new(Rc::new(VecModel::from(
                            others.iter().map(release_row).collect::<Vec<_>>(),
                        ))),
                        open: false,
                    })
                })
                .collect();
            window.set_result_groups(ModelRc::new(Rc::new(VecModel::from(groups))));
            window.set_status("".into());
        }
        Err(e) => report_cmd_error(window, "search failed", &e),
    }
}

fn set_search_tag_options(window: &Main, store: &Store) {
    let names: Vec<SharedString> = store
        .load_tags()
        .unwrap_or_default()
        .names
        .into_iter()
        .map(SharedString::from)
        .collect();
    window.set_search_tag_options(ModelRc::new(Rc::new(VecModel::from(names))));
}

/// Rebuild the torrent table from engine state and the current view snapshot.
fn recompute_jobs(window: &Main, shared: &Arc<Shared>) {
    if shared.is_locked() {
        return;
    }
    let view = view_snapshot(shared);
    let jobs = lock_engine(shared).jobs();
    // Lock order stays engine-then-store: the engine guard is released above
    // before the store is touched.
    let reduced = lock_store(shared)
        .load_settings()
        .map(|s| s.speed_reduced)
        .unwrap_or(false);
    let tags = lock_tags(shared).clone();
    let selection = apply_view(window, shared, &jobs, &view, &tags, reduced);
    sync_details(window, shared, &selection);
}

/// The torrents that look selected right now: an action hits these and no other.
fn selected_ids(window: &Main) -> Vec<String> {
    let rows = window.get_jobs();
    let selected = rows.iter().filter(|row| row.selected);
    selected.map(|row| row.id.to_string()).collect()
}

/// Ids of the rows on screen, in their order.
fn shown_job_ids(window: &Main) -> Vec<String> {
    let rows = window.get_jobs();
    rows.iter().map(|row| row.id.to_string()).collect()
}

fn apply_selection(window: &Main, shared: &Arc<Shared>, selection: Selection) {
    *lock_selected(shared) = selection.clone();
    match &selection.detail {
        Some(id) => {
            let engine = lock_engine(shared);
            push_details(window, shared, &engine, id);
        }
        None => clear_details(window),
    }
    recompute_jobs(window, shared);
    refresh_selection_tag_menu(window, shared);
}

fn run_selection_pause_resume(window: &Main, shared: &Arc<Shared>, pause: bool) {
    let ids = selected_ids(window);
    if ids.is_empty() {
        return;
    }
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    let outcome = if pause {
        commands::pause_jobs(&mut engine, &ids)
    } else {
        commands::resume_jobs(&mut engine, &ids)
    };
    for e in &outcome.errors {
        log::error!("bulk action failed: [{}] {}", e.code, e.message);
    }
    let summary = commands::bulk_summary(
        if pause { "Paused" } else { "Resumed" },
        outcome.changed,
        &outcome.errors,
    );
    refresh(window, shared, &engine, &store);
    window.set_status(summary.into());
}

fn run_selection_recheck(window: &Main, shared: &Arc<Shared>) {
    let ids = selected_ids(window);
    if ids.is_empty() {
        return;
    }
    let label = if ids.len() == 1 {
        "Checking torrent…".to_owned()
    } else {
        format!("Checking {} torrents…", ids.len())
    };
    window.set_status(label.into());
    let chosen = commands::chosen_jobs(&lock_engine(shared), &ids);
    let weak = window.as_weak();
    let shared = shared.clone();
    std::thread::spawn(move || {
        let mut checked = Vec::new();
        let mut errors: Vec<CmdError> = Vec::new();
        for (id, generation) in chosen {
            let ctx = {
                let engine = lock_engine(&shared);
                let same = engine.ensure_same(&id, generation);
                same.and_then(|()| engine.recheck_context(&id))
                    .map_err(CmdError::from)
            };
            let ctx = match ctx {
                Ok(ctx) => ctx,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            let report = match pixeltorrent::verification::verify_torrent(
                &ctx.bytes,
                &ctx.content_dir,
                ctx.selected.as_ref(),
            ) {
                Ok(report) => report,
                Err(e) => {
                    errors.push(CmdError {
                        code: "verify_fail".to_owned(),
                        message: e,
                    });
                    continue;
                }
            };
            let outcome = {
                let mut engine = lock_engine(&shared);
                commands::apply_recheck(&mut engine, &ctx, &report)
            };
            match outcome {
                Ok(outcome) => checked.push(outcome),
                Err(e) => errors.push(e),
            }
        }
        for e in &errors {
            log::error!("force recheck failed: [{}] {}", e.code, e.message);
        }
        let summary = commands::recheck_summary(&checked, &errors);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            refresh(&w, &shared, &engine, &store);
            say(&w, &shared, summary);
        });
    });
}

fn sync_details_with(
    window: &Main,
    shared: &Arc<Shared>,
    engine: &Engine<PeerSession>,
    selection: &Selection,
) {
    let wanted = selection.detail.as_deref().unwrap_or("");
    if window.get_selected_id().as_str() == wanted {
        return;
    }
    match &selection.detail {
        Some(id) => push_details(window, shared, engine, id),
        None => clear_details(window),
    }
}

fn sync_details(window: &Main, shared: &Arc<Shared>, selection: &Selection) {
    let wanted = selection.detail.as_deref().unwrap_or("");
    if window.get_selected_id().as_str() == wanted {
        return;
    }
    match &selection.detail {
        Some(id) => {
            let engine = lock_engine(shared);
            push_details(window, shared, &engine, id);
        }
        None => clear_details(window),
    }
}

/// Persist UI preferences after the view lock has been released.
fn persist_prefs(shared: &Arc<Shared>, window: &Main, prefs: &UiPrefs) {
    let store = lock_store(shared);
    if let Err(e) = commands::save_ui_prefs(&store, prefs.clone()) {
        report_cmd_error_prefixed(window, "ui preferences not saved", &e);
    }
}

fn remember_magnet(engine: &mut Engine<PeerSession>, link: &str) -> Result<String, String> {
    let magnet = librqbit::Magnet::parse(link).map_err(|e| e.to_string())?;
    let id = commands::magnet_id(&magnet).ok_or_else(|| "magnet has no info hash".to_owned())?;
    engine.backend().remember_source(
        &id,
        Source::Magnet {
            link: link.to_owned(),
        },
    );
    Ok(id)
}

fn files_title_for(kind: &FileDialogKind) -> &'static str {
    match kind {
        FileDialogKind::Edit { .. } => "Choose files to keep",
        _ => "Choose files to download",
    }
}

fn push_files_to_add(w: &AddWindow, state: &FileDialogState) {
    let rows: Vec<FileRow> = state
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !pixeltorrent::peersession::is_padding_path(&f.path))
        .map(|(i, f)| FileRow {
            index: i as i32,
            path: f.path.clone().into(),
            size: fmt_size(f.len).into(),
            priority: prio_label(state.priority.get(i).copied().unwrap_or(1)).into(),
            checked: state.checked.get(i).copied().unwrap_or(false),
        })
        .collect();
    w.set_files(ModelRc::new(Rc::new(VecModel::from(rows))));
    let total: u64 = state
        .files
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            state.checked.get(*i).copied().unwrap_or(false)
                && !pixeltorrent::peersession::is_padding_path(&f.path)
        })
        .map(|(_, f)| f.len)
        .sum();
    w.set_files_selected_size(format!("selected: {}", fmt_size(total)).into());
    w.set_files_fetching(state.fetching);
    w.set_files_visible(true);
}

fn push_files_to_ui(w: &FilesWindow, state: &FileDialogState) {
    let rows: Vec<FileRow> = state
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !pixeltorrent::peersession::is_padding_path(&f.path))
        .map(|(i, f)| FileRow {
            index: i as i32,
            path: f.path.clone().into(),
            size: fmt_size(f.len).into(),
            priority: prio_label(state.priority.get(i).copied().unwrap_or(1)).into(),
            checked: state.checked.get(i).copied().unwrap_or(false),
        })
        .collect();
    w.set_files(ModelRc::new(Rc::new(VecModel::from(rows))));
    let total: u64 = state
        .files
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            state.checked.get(*i).copied().unwrap_or(false)
                && !pixeltorrent::peersession::is_padding_path(&f.path)
        })
        .map(|(_, f)| f.len)
        .sum();
    w.set_files_selected_size(format!("selected: {}", fmt_size(total)).into());
    w.set_files_fetching(state.fetching);
    w.set_files_title(files_title_for(&state.kind).into());
}

#[track_caller]
fn lock_files(shared: &Arc<Shared>) -> Tracked<'_, Option<FileDialogState>> {
    lockcheck::lock(Lock::Files, &shared.files)
}

#[track_caller]
fn lock_files_window(shared: &Arc<Shared>) -> Tracked<'_, Option<slint::Weak<FilesWindow>>> {
    lockcheck::lock(Lock::FilesWindow, &shared.files_window)
}

#[track_caller]
fn lock_main(shared: &Arc<Shared>) -> Tracked<'_, Option<slint::Weak<Main>>> {
    lockcheck::lock(Lock::MainWindow, &shared.main_window)
}

#[track_caller]
fn lock_add(shared: &Arc<Shared>) -> Tracked<'_, AddQueue> {
    lockcheck::lock(Lock::Add, &shared.add)
}

#[track_caller]
fn lock_view(shared: &Arc<Shared>) -> Tracked<'_, ViewState> {
    lockcheck::lock(Lock::View, &shared.view)
}

#[track_caller]
fn lock_selected(shared: &Arc<Shared>) -> Tracked<'_, Selection> {
    lockcheck::lock(Lock::Selected, &shared.selected)
}

#[track_caller]
fn lock_pending_remove(shared: &Arc<Shared>) -> Tracked<'_, Vec<commands::ChosenJob>> {
    lockcheck::lock(Lock::PendingRemove, &shared.pending_remove)
}

#[track_caller]
fn lock_tags(shared: &Arc<Shared>) -> Tracked<'_, Tags> {
    lockcheck::lock(Lock::Tags, &shared.tags)
}

#[track_caller]
fn lock_held(shared: &Arc<Shared>) -> Tracked<'_, commands::HeldMessages> {
    lockcheck::lock(Lock::Held, &shared.held)
}

#[track_caller]
fn lock_launched(shared: &Arc<Shared>) -> Tracked<'_, Vec<instance::LaunchItem>> {
    lockcheck::lock(Lock::Launched, &shared.launched)
}

fn on_screen(window: &Main) -> bool {
    window.window().is_visible() && !is_minimized(window)
}

/// Asks the desktop first: on X11 Slint does not hear about minimizing.
fn is_minimized(window: &Main) -> bool {
    minimized_on_desktop(window).unwrap_or_else(|| window.window().is_minimized())
}

/// None when the desktop does not say, as on Wayland.
fn minimized_on_desktop(window: &Main) -> Option<bool> {
    window.window().with_winit_window(|w| w.is_minimized())?
}

/// Show what waited for the status bar to be on screen, if it is now.
fn show_held(window: &Main, shared: &Arc<Shared>) {
    let text = lock_held(shared).show(!shared.is_locked() && on_screen(window));
    if let Some(text) = text {
        window.set_status(text.into());
    }
}

/// A status line for work that ended in the background: kept until it can be seen.
fn say(window: &Main, shared: &Arc<Shared>, text: String) {
    lock_held(shared).hold(text);
    show_held(window, shared);
}

fn say_cmd_error(window: &Main, shared: &Arc<Shared>, context: &str, error: &CmdError) {
    log::error!("{context}: [{}] {}", error.code, error.message);
    say(window, shared, error.message.clone());
}

#[track_caller]
fn lock_dialog_guard(shared: &Arc<Shared>) -> Tracked<'_, pixeltorrent::missing::DialogGuard> {
    lockcheck::lock(Lock::DialogGuard, &shared.dialog_guard)
}

#[track_caller]
fn lock_refresh(shared: &Arc<Shared>) -> Tracked<'_, commands::RefreshStatus> {
    lockcheck::lock(Lock::Refresh, &shared.refresh)
}

#[track_caller]
fn lock_stats(shared: &Arc<Shared>) -> Tracked<'_, stats::StatsTracker> {
    lockcheck::lock(Lock::Stats, &shared.stats)
}

#[track_caller]
fn lock_qp_pending(
    shared: &Arc<Shared>,
) -> Tracked<'_, Option<pixeltorrent::quality_presets::PendingPresetChange>> {
    lockcheck::lock(Lock::PresetPending, &shared.qp_pending)
}

#[track_caller]
fn lock_qp_repair_pending(
    shared: &Arc<Shared>,
) -> Tracked<'_, Option<pixeltorrent::quality_presets::PendingRepair>> {
    lockcheck::lock(Lock::PresetRepair, &shared.qp_repair_pending)
}

type StatsLines = (Vec<stats::StatLine>, Vec<stats::StatLine>);

fn stat_rows(lines: Vec<stats::StatLine>) -> ModelRc<StatRow> {
    ModelRc::new(Rc::new(VecModel::from(
        lines
            .into_iter()
            .map(|l| StatRow {
                label: l.label.into(),
                value: l.value.into(),
            })
            .collect::<Vec<_>>(),
    )))
}

/// Fold the latest snapshot into the lifetime totals and build the Stats tab
/// lines. Takes only the stats lock; `save_path` comes from the caller.
fn update_stats(
    shared: &Arc<Shared>,
    jobs: &[Job],
    elapsed_secs: u64,
    save_path: &str,
) -> StatsLines {
    let disk = stats::disk_space(std::path::Path::new(save_path));
    let mut tracker = lock_stats(shared);
    tracker.observe(jobs, elapsed_secs);
    (
        stats::headline_lines(tracker.stats(), disk.map(|d| d.0)),
        stats::detail_lines(&tracker, jobs, disk),
    )
}

/// Write the lifetime totals if they changed. Store lock is taken after the
/// stats lock is released, keeping the stats lock a leaf.
fn save_stats_if_dirty(shared: &Arc<Shared>) {
    let snapshot = {
        let mut tracker = lock_stats(shared);
        if !tracker.is_dirty() {
            return;
        }
        tracker.mark_saved();
        tracker.stats().clone()
    };
    if let Err(e) = lock_store(shared).save_stats(&snapshot) {
        log::error!("cannot save lifetime stats: {e}");
        lock_stats(shared).mark_unsaved();
    }
}

// Plain-data details for the selected torrent. None when the id is gone.
struct DetailView {
    general: String,
    progress: f32,
    pieces: Vec<f32>,
    /// Capped copy of `pieces` for the Overview progress bar.
    bar: Vec<f32>,
    pieces_text: String,
    peers: Vec<DetailPeerRow>,
    trackers: Vec<DetailTrackerRow>,
    files: Vec<DetailFileRow>,
    paused: bool,
}

fn fmt_limit_kbps(kbps: u32) -> String {
    if kbps == 0 {
        "∞".to_owned()
    } else {
        format!("{}/s", fmt_size(kbps as u64 * 1024))
    }
}

fn fmt_avg(total_bytes: u64, active_secs: u64) -> String {
    match total_bytes.checked_div(active_secs) {
        Some(avg) => fmt_speed(avg),
        None => "—".to_owned(),
    }
}

fn detail_date(ts: Option<u64>) -> String {
    match ts {
        Some(t) if t > 0 => date_short(t),
        _ => "—".to_owned(),
    }
}

fn detail_view(engine: &Engine<PeerSession>, tags: &Tags, id: &str) -> Option<DetailView> {
    use pixeltorrent::engine::format_duration_secs;
    let d = commands::details_job(engine, id).ok()?;
    let j = &d.job;
    let mut general = format!(
        "{} [{}]\nsize {} · {:.1}%",
        j.name,
        state_text(&j.state),
        fmt_size(j.size_bytes),
        j.progress
    );
    // Pieces bar payload: downsampled have-bitfield, refreshed each tick.
    let (pieces, bar, pieces_text) = match &d.pieces {
        Some(p) => {
            let total = p.have.len();
            let have = p.have.iter().filter(|b| **b).count();
            (
                pixeltorrent::engine::downsample_pieces(&p.have, total.min(2000)),
                pixeltorrent::engine::downsample_pieces(&p.have, 400),
                format!(
                    "Pieces: {} × {} (have {})",
                    total,
                    fmt_size(p.piece_length as u64),
                    have
                ),
            )
        }
        None => (Vec::new(), Vec::new(), "Pieces: —".to_owned()),
    };
    if j.state == JobState::Active {
        general += &format!(
            "\n{} down · {} up · {} peers",
            fmt_speed(j.down_speed),
            fmt_speed(j.up_speed),
            j.peers
        );
        if let Some(eta) = j.eta_secs {
            general += &format!(" · ETA {}", fmt_eta(eta));
        }
    }
    general += "\n\nTransfer";
    general += &format!("\nTime Active: {}", format_duration_secs(d.active_secs));
    general += &format!("\nSeeded For: {}", format_duration_secs(d.seeded_secs));
    general += &format!(
        "\nETA: {}",
        j.eta_secs.map(fmt_eta).unwrap_or_else(|| "∞".to_owned())
    );
    general += &format!("\nConnections: {} (max {})", j.peers, d.peer_limit);
    general += &format!(
        "\nDownloaded: {} ({} this session)",
        fmt_size(d.downloaded_total),
        fmt_size(d.downloaded_session)
    );
    general += &format!(
        "\nUploaded: {} ({} this session)",
        fmt_size(d.uploaded_total),
        fmt_size(d.uploaded_session)
    );
    general += &format!("\nSeeds: {} connected", d.seeds);
    general += &format!("\nPeers: {} connected ({} seen)", j.peers, d.peers_seen);
    general += &format!(
        "\nDownload Speed: {} ({} avg)",
        fmt_speed(j.down_speed),
        fmt_avg(d.downloaded_total, d.active_secs)
    );
    general += &format!(
        "\nUpload Speed: {} ({} avg)",
        fmt_speed(j.up_speed),
        fmt_avg(d.uploaded_total, d.active_secs)
    );
    general += &format!("\nDownload Limit: {}", fmt_limit_kbps(d.down_limit_kbps));
    general += &format!("\nUpload Limit: {}", fmt_limit_kbps(d.up_limit_kbps));
    general += &format!("\nShare Ratio: {:.2}", j.ratio);
    general += &format!(
        "\nWasted: {}",
        pixeltorrent::engine::display_wasted(j.state, d.wasted_bytes)
            .map(fmt_size)
            .unwrap_or_else(|| "—".to_owned())
    );
    general += &format!(
        "\nPopularity: {}",
        pixeltorrent::engine::popularity(j.ratio, d.active_secs)
            .map(|p| format!("{p:.2}"))
            .unwrap_or_else(|| "—".to_owned())
    );
    general += "\n\nInformation";
    general += &format!("\nTotal Size: {}", fmt_size(j.size_bytes));
    general += &format!("\n{pieces_text}");
    general += &format!(
        "\nCreated On: {}",
        detail_date(d.meta.as_ref().and_then(|m| m.creation_date))
    );
    general += &format!("\nAdded On: {}", detail_date(Some(j.added_at)));
    general += &format!("\nCompleted On: {}", detail_date(d.completed_at));
    general += &format!("\nInfo Hash: {}", d.info_hash);
    general += &format!("\nSave Path: {}", d.content_dir);
    general += &format!(
        "\nCreated By: {}",
        d.meta
            .as_ref()
            .and_then(|m| m.created_by.clone())
            .unwrap_or_else(|| "—".to_owned())
    );
    general += &format!(
        "\nComment: {}",
        d.meta
            .as_ref()
            .and_then(|m| m.comment.clone())
            .unwrap_or_else(|| "—".to_owned())
    );
    general += &format!("\nSave Dir: {}", d.save_dir);
    let job_tags = tags.tags_for(&d.job.id);
    let tags_text = if job_tags.is_empty() {
        "—".to_owned()
    } else {
        job_tags.join(", ")
    };
    general += &format!("\nTags: {tags_text}");
    let dash = |s: &str| {
        if s.trim().is_empty() {
            "—".to_owned()
        } else {
            s.to_owned()
        }
    };
    let opt_u32 = |v: Option<u32>| v.map(|n| n.to_string()).unwrap_or_else(|| "—".to_owned());
    let peers = d
        .peers
        .iter()
        .map(|p| DetailPeerRow {
            country: if p.country.trim().is_empty() {
                "-".to_owned()
            } else {
                p.country.clone()
            }
            .into(),
            addr: p.addr.clone().into(),
            port: if p.port == 0 {
                "—".to_owned()
            } else {
                p.port.to_string()
            }
            .into(),
            connection: dash(&p.connection).into(),
            flags: dash(&p.flags).into(),
            client: p.client.clone().into(),
            progress: "—".into(),
            down: "—".into(),
            up: "—".into(),
            downloaded: fmt_size(p.downloaded_bytes).into(),
            uploaded: fmt_size(p.uploaded_bytes).into(),
            relevance: "—".into(),
        })
        .collect();
    let mut tracker_rows: Vec<&pixeltorrent::engine::TrackerRow> = d.trackers.iter().collect();
    tracker_rows.sort_by_key(|t| t.status != "Working");
    let trackers = tracker_rows
        .into_iter()
        .map(|t| DetailTrackerRow {
            url: t.url.clone().into(),
            tier: t.tier.to_string().into(),
            protocol: dash(&t.protocol).into(),
            status: dash(&t.status).into(),
            peers: opt_u32(t.peers).into(),
            seeds: opt_u32(t.seeds).into(),
            leeches: opt_u32(t.leeches).into(),
            downloaded: opt_u32(t.downloaded).into(),
            message: dash(&t.message).into(),
            next_announce: t
                .next_announce
                .map(|s| format!("in {s}s"))
                .unwrap_or_else(|| "—".to_owned())
                .into(),
        })
        .collect();
    let files = d
        .files
        .iter()
        .filter(|f| !pixeltorrent::peersession::is_padding_path(&f.name))
        .map(|f| DetailFileRow {
            index: f.index as i32,
            name: f.name.clone().into(),
            info: format!(
                "{} · {:.0}% · {}",
                fmt_size(f.size),
                f.progress * 100.0,
                if f.included { "included" } else { "excluded" }
            )
            .into(),
            included: f.included,
        })
        .collect();
    Some(DetailView {
        general,
        progress: (j.progress / 100.0).clamp(0.0, 1.0),
        pieces,
        bar,
        pieces_text,
        peers,
        trackers,
        files,
        paused: j.is_user_paused(),
    })
}

fn clear_details(w: &Main) {
    w.set_selected_id("".into());
    w.set_selected_paused(false);
    w.set_detail_general("".into());
    w.set_detail_progress(0.0);
    w.set_detail_pieces(ModelRc::new(Rc::new(VecModel::from(Vec::<f32>::new()))));
    w.set_detail_bar(ModelRc::new(Rc::new(VecModel::from(Vec::<f32>::new()))));
    w.set_detail_pieces_text("".into());
    w.set_detail_peers(ModelRc::new(Rc::new(VecModel::from(
        Vec::<DetailPeerRow>::new(),
    ))));
    w.set_detail_trackers(ModelRc::new(Rc::new(VecModel::from(
        Vec::<DetailTrackerRow>::new(),
    ))));
    w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(
        Vec::<DetailFileRow>::new(),
    ))));
}

fn push_details(w: &Main, shared: &Arc<Shared>, engine: &Engine<PeerSession>, id: &str) {
    let tags = lock_tags(shared).clone();
    match detail_view(engine, &tags, id) {
        Some(v) => {
            w.set_selected_id(id.into());
            w.set_selected_paused(v.paused);
            w.set_detail_general(v.general.into());
            w.set_detail_progress(v.progress);
            w.set_detail_pieces(ModelRc::new(Rc::new(VecModel::from(v.pieces))));
            w.set_detail_bar(ModelRc::new(Rc::new(VecModel::from(v.bar))));
            w.set_detail_pieces_text(v.pieces_text.into());
            if let Some(model) = changed_model(w.get_detail_peers(), v.peers) {
                w.set_detail_peers(model);
            }
            if let Some(model) = changed_model(w.get_detail_trackers(), v.trackers) {
                w.set_detail_trackers(model);
            }
            w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(v.files))));
        }
        None => clear_details(w),
    }
}

fn sync_tag_menu(window: &Main, tags: &Tags, ids: &[String]) {
    let rows: Vec<TagMenuItem> = tags
        .names
        .iter()
        .map(|name| TagMenuItem {
            name: name.clone().into(),
            checked: !ids.is_empty() && ids.iter().all(|id| tags.is_assigned(id, name)),
        })
        .collect();
    // Update in place so the open tag menu keeps its scroll position.
    let current = window.get_tag_menu();
    if current.row_count() == rows.len() {
        for (i, row) in rows.into_iter().enumerate() {
            if current.row_data(i).as_ref() != Some(&row) {
                current.set_row_data(i, row);
            }
        }
        return;
    }
    window.set_tag_menu(ModelRc::new(Rc::new(VecModel::from(rows))));
}

fn refresh_tag_menu(window: &Main, shared: &Arc<Shared>, job_id: &str) {
    let tags = lock_tags(shared).clone();
    sync_tag_menu(window, &tags, &[job_id.to_owned()]);
}

/// Tag ticks for the row menu: checked when every selected torrent has the tag.
fn refresh_selection_tag_menu(window: &Main, shared: &Arc<Shared>) {
    let ids = selected_ids(window);
    let tags = lock_tags(shared).clone();
    sync_tag_menu(window, &tags, &ids);
}

fn find_video_file(dir: &Path, depth: u8) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "mkv" | "mp4" | "avi" | "webm" | "mov" | "m4v" | "ts" | "m2ts"
            ) {
                return Some(path);
            }
        } else if path.is_dir() {
            dirs.push(path);
        }
    }
    for child in dirs {
        if let Some(found) = find_video_file(&child, depth - 1) {
            return Some(found);
        }
    }
    None
}

/// Open a job's downloaded video (falling back to its folder), or reveal
/// the file in the file manager. No engine/store lock is held while spawning.
fn open_or_reveal_job(window: &Main, shared: &Arc<Shared>, id: &str, reveal: bool) {
    let details = {
        let engine = lock_engine(shared);
        commands::details_job(&engine, id)
    };
    let details = match details {
        Ok(d) => d,
        Err(e) => {
            report_cmd_error(window, "command failed", &e);
            return;
        }
    };
    if details.content_dir.trim().is_empty() {
        window.set_status("download folder unavailable".into());
        return;
    }
    let dir = PathBuf::from(&details.content_dir);
    if !dir.exists() {
        report_error(window, "download folder not found", dir.display());
        return;
    }
    let mut video = commands::job_video_path(&details);
    // Scan the folder only when it belongs to this job alone. In flat mode
    // the content dir is the shared save root and may hold other torrents.
    if video.is_none() && !details.flat && dir.is_dir() {
        video = find_video_file(&dir, 3);
    }
    if video.is_none() && dir.is_file() {
        video = Some(dir.clone());
    }
    let result = platform::open(video.as_deref().unwrap_or(&dir), reveal && video.is_some());
    match result {
        Ok(_) => window.set_status("".into()),
        Err(e) => report_error(window, "cannot open in the file manager", e),
    }
}

/// Double-click on a torrent: a finished one opens its file (a chooser when it
/// has several); anything unfinished does nothing.
fn open_job_smart(window: &Main, shared: &Arc<Shared>, id: &str) {
    let details = {
        let engine = lock_engine(shared);
        commands::details_job(&engine, id)
    };
    let details = match details {
        Ok(d) => d,
        Err(e) => {
            report_cmd_error(window, "command failed", &e);
            return;
        }
    };
    if !details.job.is_finished() {
        return;
    }
    let base = PathBuf::from(&details.content_dir);
    let mut found: Vec<(String, PathBuf, u64)> = Vec::new();
    if base.is_file() {
        let name = base
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        found.push((name, base.clone(), details.job.size_bytes));
    } else {
        for f in details.files.iter().filter(|f| f.included) {
            let path = base.join(&f.name);
            if path.is_file() {
                found.push((f.name.clone(), path, f.size));
            }
        }
    }
    match found.len() {
        0 => window.set_status("The files are not on disk".into()),
        1 => open_file(window, &found[0].1),
        _ => {
            // Videos first, then the rest, each alphabetical.
            found.sort_by(|a, b| {
                commands::is_video_path(&b.1)
                    .cmp(&commands::is_video_path(&a.1))
                    .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
            });
            let rows: Vec<OpenFileRow> = found
                .into_iter()
                .map(|(name, path, size)| OpenFileRow {
                    name: name.into(),
                    path: path.to_string_lossy().into_owned().into(),
                    size: stats::fmt_bytes(size).into(),
                })
                .collect();
            window.set_open_pick_files(ModelRc::new(Rc::new(VecModel::from(rows))));
            window.set_open_pick_title(details.job.name.clone().into());
        }
    }
}

fn open_file(window: &Main, path: &Path) {
    match platform::open(path, false) {
        Ok(_) => window.set_status("".into()),
        Err(e) => report_error(window, "cannot open the file", e),
    }
}

#[track_caller]
fn lock_add_window(shared: &Arc<Shared>) -> Tracked<'_, Option<slint::Weak<AddWindow>>> {
    lockcheck::lock(Lock::AddWindow, &shared.add_window)
}

/// Remember the speed group picked in the open Add torrent window for `id`.
fn note_add_group(shared: &Arc<Shared>, id: &str) {
    let group = lock_add_window(shared)
        .clone()
        .and_then(|a| a.upgrade())
        .map(|a| a.get_speed_group().to_string());
    if let Some(group) = group {
        automation_ui::queue_group(shared, id, &group);
    }
}

fn clear_fetch_status(window: &Main) {
    if let Some(status) = add_flow::cleared_fetch_status(window.get_status().as_str()) {
        window.set_status(status.into());
    }
}

fn clear_fetch_status_from_shared(shared: &Arc<Shared>) {
    if let Some(w) = lock_main(shared).clone().and_then(|m| m.upgrade()) {
        clear_fetch_status(&w);
    }
}

fn cancel_add_window(shared: &Arc<Shared>, win: &AddWindow) {
    let _ = lock_files(shared).take();
    let _ = win.hide();
    *lock_add_window(shared) = None;
    clear_fetch_status_from_shared(shared);
    close_add(shared);
}

/// The open item was added or cancelled: go on with the next one, once the
/// Add window's own callback has ended.
fn close_add(shared: &Arc<Shared>) {
    lock_add(shared).close();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || open_next_add(&shared));
}

/// Queue something for the Add window, which opens now if it can.
fn offer_add(shared: &Arc<Shared>, source: PendingSource, layout: Option<ContentLayout>) {
    if !lock_add(shared).offer(AddItem { source, layout }) {
        return post_status(shared, add_flow::refused_text(1));
    }
    open_next_add(shared);
    if shared.is_locked() {
        return;
    }
    // Also for a link that is open already: otherwise nothing seems to happen.
    if let Some(add) = lock_add_window(shared).clone().and_then(|a| a.upgrade()) {
        add.window().set_minimized(false);
        add.window().with_winit_window(|w| w.focus_window());
    }
    let waiting = lock_add(shared).waiting();
    if waiting == 0 {
        return;
    }
    if let Some(w) = lock_main(shared).clone().and_then(|w| w.upgrade()) {
        w.set_status(format!("{waiting} more to add after the open Add window closes").into());
    }
}

/// Open the Add window for the next item, unless one is open or the app is
/// locked. An item that cannot be added is reported and passed over.
fn open_next_add(shared: &Arc<Shared>) {
    let Some(w) = lock_main(shared).clone().and_then(|w| w.upgrade()) else {
        return;
    };
    let mut problems = Vec::new();
    loop {
        let next = lock_add(shared).open_next(shared.is_locked());
        let Some((item, choices)) = next else { break };
        match open_add_item(shared, &w, &item, choices) {
            Ok(()) => break,
            Err(e) => {
                log::error!("cannot add: [{}] {}", e.code, e.message);
                problems.push(e.message);
                lock_add(shared).close();
            }
        }
    }
    let _ = save_waiting(shared);
    for problem in problems {
        say(&w, shared, problem);
    }
}

/// The app can be closed before the Add window gets to these.
fn save_waiting(shared: &Arc<Shared>) -> Result<(), String> {
    let Some(items) = lock_add(shared).to_save() else {
        return Ok(());
    };
    let saved = lock_store(shared).save_waiting_adds(&items);
    saved.map_err(|e| {
        let problem = format!("cannot save the links that wait to be added: {e}");
        log::error!("{problem}");
        lock_add(shared).save_failed();
        problem
    })
}

fn open_add_item(
    shared: &Arc<Shared>,
    w: &Main,
    item: &AddItem,
    choices: Option<AddChoices>,
) -> Result<(), CmdError> {
    item.source.check()?;
    let AddItem {
        source: PendingSource::Magnet(link),
        layout: None,
    } = item
    else {
        open_add_window(shared, item);
        restore_choices(shared, w, choices);
        return Ok(());
    };
    let id = commands::check_magnet_new(&*lock_engine(shared), link)?;
    open_add_window(shared, item);
    if restore_choices(shared, w, choices) {
        return Ok(());
    }
    let engine = lock_engine(shared);
    let store = lock_store(shared);
    if stage_magnet(shared, w, &store, &id, link) {
        refresh(w, shared, &engine, &store);
    }
    Ok(())
}

fn add_destination(win: &AddWindow) -> AddDestination {
    AddDestination {
        dir: win.get_save_dir().to_string(),
        paused: win.get_paused(),
        layout: ContentLayout::from_key(&win.get_content_layout()),
    }
}

/// Take what is chosen in the Add window, before locking closes it.
fn take_choices(shared: &Arc<Shared>) -> Option<AddChoices> {
    let win = lock_add_window(shared).clone().and_then(|w| w.upgrade())?;
    let files = lock_files(shared).take();
    Some(AddChoices {
        dest: add_destination(&win),
        group: win.get_speed_group().into(),
        files: files.filter(|s| !matches!(s.kind, FileDialogKind::Edit { .. })),
    })
}

/// Show in the new Add window what was chosen before locking. True when that
/// had a file list, or one was being fetched.
fn restore_choices(shared: &Arc<Shared>, w: &Main, choices: Option<AddChoices>) -> bool {
    let win = lock_add_window(shared).clone().and_then(|w| w.upgrade());
    let (Some(win), Some(choices)) = (win, choices) else {
        return false;
    };
    win.set_save_dir(choices.dest.dir.into());
    win.set_paused(choices.dest.paused);
    win.set_content_layout(choices.dest.layout.as_key().into());
    // The group can be gone since: these choices also come from an earlier run.
    let group = slint::SharedString::from(choices.group);
    if automation_ui::group_choices(shared).contains(&group) {
        win.set_speed_group(group);
    }
    let Some(state) = choices.files else {
        return false;
    };
    push_files_to_add(&win, &state);
    if state.fetching {
        w.set_status(add_flow::FETCHING_FILE_LIST.into());
    }
    *lock_files(shared) = Some(state);
    true
}

fn hide_add_window(shared: &Arc<Shared>) {
    let win = lock_add_window(shared).clone().and_then(|w| w.upgrade());
    if let Some(win) = win {
        let _ = win.hide();
    }
    *lock_add_window(shared) = None;
    clear_fetch_status_from_shared(shared);
}

fn confirm_add(shared: &Arc<Shared>, pending: PendingSource, dest: AddDestination) {
    let Some(w) = lock_main(shared).clone().and_then(|m| m.upgrade()) else {
        return;
    };
    if dest.dir.trim().is_empty() {
        w.set_status("source and folder must be non-empty".into());
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dest.dir) {
        report_error(&w, "cannot create folder", e);
        return;
    }
    match pending {
        PendingSource::File(path) => {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => {
                    w.set_status("unreadable .torrent file".into());
                    return;
                }
            };
            confirm_torrent_bytes(shared, &w, bytes, dest);
        }
        PendingSource::Torrent { bytes, .. } => {
            confirm_torrent_bytes(shared, &w, bytes, dest);
        }
        PendingSource::Magnet(link) => {
            let engine = lock_engine(shared);
            let store = lock_store(shared);
            let id = match commands::check_magnet_new(&engine, &link) {
                Ok(id) => id,
                Err(e) => {
                    report_cmd_error(&w, "command failed", &e);
                    return;
                }
            };
            if !stage_magnet(shared, &w, &store, &id, &link) {
                return;
            }
            refresh(&w, shared, &engine, &store);
        }
    }
}

/// Commit .torrent bytes: multi-file opens the file chooser, single-file
/// adds immediately with paused applied at add time.
fn confirm_torrent_bytes(shared: &Arc<Shared>, w: &Main, bytes: Vec<u8>, dest: AddDestination) {
    let confirmed =
        add_flow::confirm_torrent(&shared.engine, &shared.store, &shared.files, &bytes, &dest);
    match confirmed {
        Ok(add_flow::Confirmed::PickFiles) => {
            let add = lock_add_window(shared).clone().and_then(|a| a.upgrade());
            if let Some(a) = add {
                if let Some(state) = lock_files(shared).as_ref() {
                    push_files_to_add(&a, state);
                }
            }
            w.set_status("".into());
            refresh_main(shared);
        }
        Ok(add_flow::Confirmed::Added(id)) => {
            note_add_group(shared, &id);
            let engine = lock_engine(shared);
            let store = lock_store(shared);
            finish_add(w, &store, &dest.dir);
            hide_add_window(shared);
            close_add(shared);
            refresh(w, shared, &engine, &store);
        }
        Err(e) => report_cmd_error(w, "command failed", &e),
    }
}

// Validates nothing: the caller checked the magnet already. Creates the
// fetching file-selection state and pushes it to the open Add window.
fn stage_magnet(shared: &Arc<Shared>, w: &Main, store: &Store, id: &str, source: &str) -> bool {
    // Stage only: the job is added on commit, so the file list, dir and
    // priorities are all chosen on this one page first.
    let (dir, paused) = store
        .load_settings()
        .map(|s| (commands::dialog_start_dir(&s), s.start_paused))
        .unwrap_or_default();
    *lock_files(shared) = Some(FileDialogState {
        kind: FileDialogKind::NewMagnet {
            id: id.to_owned(),
            link: source.to_owned(),
            dir: dir.clone(),
            paused,
            tries: 0,
            generation: add_flow::next_generation(),
        },
        files: Vec::new(),
        checked: Vec::new(),
        priority: Vec::new(),
        fetching: true,
    });
    let add = lock_add_window(shared).clone().and_then(|a| a.upgrade());
    if let Some(a) = add {
        if let Some(state) = lock_files(shared).as_ref() {
            push_files_to_add(&a, state);
        }
    }
    if let Ok(mut settings) = store.load_settings() {
        settings.last_used_dir = dir;
        if let Err(e) = store.save_settings(&settings) {
            report_error(w, "settings not saved", e);
            return false;
        }
    }
    w.set_status(add_flow::FETCHING_FILE_LIST.into());
    true
}

fn commit_new_files(shared: &Arc<Shared>) {
    let Some(w) = lock_main(shared).clone().and_then(|m| m.upgrade()) else {
        return;
    };
    // Folder, "Start paused" and layout are read from the page as it is now.
    let add = lock_add_window(shared).clone().and_then(|a| a.upgrade());
    let page = add.map(|a| add_destination(&a));
    let staged_id = lock_files(shared)
        .as_ref()
        .and_then(|state| match &state.kind {
            FileDialogKind::NewFile { id, .. } | FileDialogKind::NewMagnet { id, .. } => {
                Some(id.clone())
            }
            FileDialogKind::Edit { .. } => None,
        });
    match add_flow::commit_staged(&shared.engine, &shared.store, &shared.files, page) {
        Ok(Some(dir)) => {
            if let Some(id) = &staged_id {
                note_add_group(shared, id);
            }
            finish_add(&w, &lock_store(shared), &dir);
            hide_add_window(shared);
            close_add(shared);
        }
        Ok(None) => return,
        Err(e) => report_cmd_error(&w, "command failed", &e),
    }
    refresh_main(shared);
}

/// Open the Add window, optionally presetting the content layout (manual
/// feed downloads preset the matching rule's override, else the default).
fn open_add_window(shared: &Arc<Shared>, item: &AddItem) {
    hide_add_window(shared);
    let stale = !matches!(
        lock_files(shared).as_ref(),
        Some(state) if matches!(state.kind, FileDialogKind::Edit { .. })
    );
    if stale {
        *lock_files(shared) = None;
    }
    let summary = match &item.source {
        PendingSource::Magnet(link) => commands::add_summary(link, false),
        PendingSource::File(path) => commands::add_summary(path, true),
        PendingSource::Torrent { name, .. } => commands::add_summary(name, true),
    };
    let store = lock_store(shared);
    let (dir, layout, start_paused) = store
        .load_settings()
        .map(|s| {
            (
                commands::dialog_start_dir(&s),
                item.layout.unwrap_or_else(|| s.ui.layout()),
                s.start_paused,
            )
        })
        .unwrap_or_default();
    drop(store);
    let win = AddWindow::new().expect("add window failed");
    win.set_dark_theme(view_snapshot(shared).prefs.dark_theme);
    win.set_source_summary(summary.into());
    win.set_save_dir(dir.into());
    win.set_content_layout(layout.as_key().into());
    win.set_paused(start_paused);
    win.set_group_choices(ModelRc::new(VecModel::from(automation_ui::group_choices(
        shared,
    ))));
    win.set_files_visible(false);
    win.set_files_fetching(false);
    {
        let itself = win.as_weak();
        win.on_browse(move || {
            let Some(w) = itself.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_save_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_toggle_file(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            if !matches!(
                state.kind,
                FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
            ) {
                return;
            }
            let i = index as usize;
            if i < state.checked.len() {
                state.checked[i] = !state.checked[i];
                push_files_to_add(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cycle_priority(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            if !matches!(
                state.kind,
                FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
            ) {
                return;
            }
            let i = index as usize;
            if i < state.priority.len() {
                state.priority[i] = (state.priority[i] + 1) % 3;
                push_files_to_add(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_all_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(true);
            push_files_to_add(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_none_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(false);
            push_files_to_add(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cancel(move || {
            let Some(w) = itself.upgrade() else { return };
            cancel_add_window(&shared, &w);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.window().on_close_requested(move || {
            if let Some(w) = itself.upgrade() {
                cancel_add_window(&shared, &w);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_confirm(move || {
            let Some(w) = itself.upgrade() else { return };
            let staged = matches!(
                lock_files(&shared).as_ref(),
                Some(state) if matches!(
                    state.kind,
                    FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. }
                )
            );
            if staged {
                commit_new_files(&shared);
                return;
            }
            let dest = add_destination(&w);
            let Some(item) = lock_add(&shared).open().cloned() else {
                return;
            };
            confirm_add(&shared, item.source, dest);
        });
    }
    win.show().expect("add window show failed");
    *lock_add_window(shared) = Some(win.as_weak());
}

fn hide_files_window(shared: &Arc<Shared>) {
    let win = lock_files_window(shared).clone().and_then(|w| w.upgrade());
    if let Some(win) = win {
        let _ = win.hide();
    }
    *lock_files_window(shared) = None;
}

fn refresh_main(shared: &Arc<Shared>) {
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    let engine = lock_engine(shared);
    let store = lock_store(shared);
    refresh(&w, shared, &engine, &store);
}

fn open_files_window(shared: &Arc<Shared>) {
    if shared.is_locked() {
        return;
    }
    hide_files_window(shared);
    let win = FilesWindow::new().expect("files window failed");
    win.set_dark_theme(view_snapshot(shared).prefs.dark_theme);
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_toggle_file(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            let i = index as usize;
            if i < state.checked.len() {
                state.checked[i] = !state.checked[i];
                push_files_to_ui(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_cycle_priority(move |index| {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            let i = index as usize;
            if i < state.priority.len() {
                state.priority[i] = (state.priority[i] + 1) % 3;
                push_files_to_ui(&w, state);
            }
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_all_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(true);
            push_files_to_ui(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_select_none_files(move || {
            let Some(w) = itself.upgrade() else { return };
            let mut dlg = lock_files(&shared);
            let Some(state) = dlg.as_mut() else { return };
            state.checked.fill(false);
            push_files_to_ui(&w, state);
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_files_cancel(move || {
            let Some(w) = itself.upgrade() else { return };
            let _ = lock_files(&shared).take();
            let _ = w.hide();
            *lock_files_window(&shared) = None;
        });
    }
    {
        let itself = win.as_weak();
        let shared = shared.clone();
        win.on_files_confirm(move || {
            let Some(w) = itself.upgrade() else { return };
            let state = lock_files(&shared).take();
            let Some(state) = state else {
                let _ = w.hide();
                return;
            };
            let only: HashSet<usize> = state
                .checked
                .iter()
                .enumerate()
                .filter(|(_, c)| **c)
                .map(|(i, _)| i)
                .collect();
            let only = (only.len() != state.files.len()).then_some(only);
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let main = lock_main(&shared).clone().and_then(|m| m.upgrade());
            // This window only edits existing jobs now; always reapply the
            // order to clear a stale one.
            let order = commands::priority_order(&state.files, &state.checked, &state.priority);
            let FileDialogKind::Edit { id, generation } = state.kind else {
                let _ = w.hide();
                *lock_files_window(&shared) = None;
                return;
            };
            let only = only.map(|o| o.into_iter().collect()).unwrap_or_default();
            let same = engine.ensure_same(&id, generation).map_err(CmdError::from);
            if let Err(e) = same.and_then(|()| commands::set_only_files(&mut engine, &id, only)) {
                if let Some(ref m) = main {
                    report_cmd_error(m, "command failed", &e);
                }
            } else {
                if let Err(e) = commands::set_file_priorities(&mut engine, &id, order) {
                    if let Some(ref m) = main {
                        report_cmd_error(m, "command failed", &e);
                    }
                }
                if let Some(ref m) = main {
                    m.set_status("".into());
                }
            }
            let _ = w.hide();
            *lock_files_window(&shared) = None;
            drop(engine);
            drop(store);
            refresh_main(&shared);
        });
    }
    if let Some(state) = lock_files(shared).as_ref() {
        push_files_to_ui(&win, state);
    }
    win.show().expect("files window show failed");
    *lock_files_window(shared) = Some(win.as_weak());
}

fn finish_add(w: &Main, store: &Store, dir: &str) {
    if let Ok(mut settings) = store.load_settings() {
        settings.last_used_dir = dir.to_owned();
        if let Err(e) = store.save_settings(&settings) {
            report_error(w, "added, but settings not saved", e);
            return;
        }
    }
    w.set_status("".into());
}

fn feed_host(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn feed_display_title(feed: &Feed) -> String {
    if !feed.name.trim().is_empty() {
        feed.name.trim().to_owned()
    } else {
        feed_host(&feed.url)
    }
}

fn smart_summary(feed: &Feed) -> String {
    let mut parts = Vec::new();
    if !feed.min_quality.trim().is_empty() {
        parts.push(format!("{}+", feed.min_quality.trim()));
    }
    for value in [
        &feed.source,
        &feed.video_codec,
        &feed.audio_codec,
        &feed.version,
    ] {
        if !value.trim().is_empty() {
            parts.push(value.trim().to_owned());
        }
    }
    if !feed.group.trim().is_empty() {
        parts.push(format!("group:{}", feed.group.trim()));
    }
    if !feed.episodes.trim().is_empty() {
        parts.push(format!("ep:{}", feed.episodes.trim()));
    }
    for (label, value) in [("must", &feed.must), ("not", &feed.must_not)] {
        if !value.trim().is_empty() {
            parts.push(format!("{label}:{}", value.trim()));
        }
    }
    if parts.is_empty() {
        "no rule filters".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn date_short(ts: u64) -> String {
    if ts == 0 {
        return "unknown date".to_owned();
    }
    pixeltorrent::stats::fmt_date(automation::local_unix(ts))
}

/// Plain-language badge line for a release title, shared by the feed list
/// and the search hits. Service is detail-only.
fn badge_line(title: &str) -> String {
    release::badges(&release::parse(title))
        .into_iter()
        .filter(|(_, kind)| *kind != "service")
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Every tag bubble for a feed row; the row clips whatever does not fit.
fn row_chips(title: &str) -> (Vec<FeedBadgeRow>, String) {
    // `end` is where each bubble finishes, in px from the row's left edge, so
    // the row can show as many as fit and count the rest. Slightly wide on
    // purpose: a bubble that is hidden early costs less than one that spills.
    let mut end = 0;
    let all: Vec<FeedBadgeRow> = release::badges(&release::parse(title))
        .into_iter()
        .filter(|(_, kind)| *kind != "service")
        .map(|(text, kind)| {
            end += text.chars().count() as i32 * 7 + 20;
            FeedBadgeRow {
                text: text.into(),
                kind: kind.into(),
                tip: release::badge_tip(kind).into(),
                end,
            }
        })
        .collect();
    (all, String::new())
}

fn clear_feed_detail(window: &Main) {
    window.set_feed_detail_has_item(false);
    window.set_feed_detail_feed_id("".into());
    window.set_feed_detail_title("".into());
    window.set_feed_detail_link("".into());
    window.set_feed_detail_meta("".into());
    window.set_feed_detail_match("".into());
    window.set_feed_detail_matches(false);
    window.set_feed_detail_chip_rows(ModelRc::new(Rc::new(VecModel::from(Vec::<ChipRow>::new()))));
    window.set_feed_detail_fields(ModelRc::new(Rc::new(VecModel::from(
        Vec::<FeedDetailRow>::new(),
    ))));
}

/// Lay the item's tag bubbles out in rows that fit the details panel, so a
/// wider panel shows more per row and nothing is hidden behind a "+N".
fn set_detail_chips(window: &Main, title: &str) {
    let parsed = release::parse(title);
    let budget = (window.get_feed_detail_w().max(0.0) as usize)
        .saturating_sub(32)
        .max(120);
    let mut primary = Vec::new();
    let mut extra = Vec::new();
    for (text, kind) in release::badges(&parsed) {
        if kind == "service" {
            continue;
        }
        let badge = FeedBadgeRow {
            text: text.into(),
            kind: kind.into(),
            tip: release::badge_tip(kind).into(),
            end: 0,
        };
        if kind == "quality" || kind == "resolution" || kind == "episode" {
            primary.push(badge);
        } else {
            extra.push(badge);
        }
    }
    let mut rows = Vec::new();
    for group in [primary, extra] {
        let mut row: Vec<FeedBadgeRow> = Vec::new();
        let mut used = 0usize;
        for badge in group {
            let width = badge.text.chars().count() * 13 / 2 + 18;
            if !row.is_empty() && used + 4 + width > budget {
                rows.push(ChipRow {
                    chips: ModelRc::new(Rc::new(VecModel::from(std::mem::take(&mut row)))),
                });
                used = 0;
            }
            used += width + if row.is_empty() { 0 } else { 4 };
            row.push(badge);
        }
        if !row.is_empty() {
            rows.push(ChipRow {
                chips: ModelRc::new(Rc::new(VecModel::from(row))),
            });
        }
    }
    window.set_feed_detail_chip_rows(ModelRc::new(Rc::new(VecModel::from(rows))));
}

fn set_feed_detail(
    window: &Main,
    feed: &Feed,
    entry: &CachedEntry,
    status: &following::ItemStatus,
) {
    let parsed = release::parse(&entry.title);
    window.set_feed_detail_has_item(true);
    window.set_feed_detail_feed_id(feed.id.clone().into());
    window.set_feed_detail_title(entry.title.clone().into());
    window.set_feed_detail_link(entry.link.clone().into());
    window.set_feed_detail_meta(
        format!("{} · {}", date_short(entry.time), feed_host(&feed.url)).into(),
    );
    window.set_feed_detail_matches(status.will_download);
    window.set_feed_detail_match(status.text.clone().into());
    set_detail_chips(window, &entry.title);

    let mut fields: Vec<FeedDetailRow> = Vec::new();
    let mut push = |label: &str, value: String| {
        fields.push(FeedDetailRow {
            label: label.into(),
            value: value.into(),
        });
    };
    if let Some(t) = &parsed.title {
        push("Title", t.clone());
    }
    let quality = match (parsed.quality, parsed.resolution.as_deref()) {
        (Some(q), Some(res)) => Some(format!("{} ({res})", q.as_str())),
        (Some(q), None) => Some(q.as_str().to_owned()),
        (None, Some(res)) => Some(res.to_owned()),
        (None, None) => None,
    };
    if let Some(q) = quality {
        push("Quality", q);
    }
    if let Some(v) = &parsed.source {
        push("Source", v.clone());
    }
    if let Some(v) = &parsed.video_codec {
        push("Video", v.clone());
    }
    if let Some(a) = &parsed.audio_codec {
        let value = match &parsed.audio_channels {
            Some(ch) => format!("{a} {ch}"),
            None => a.clone(),
        };
        push("Audio", value);
    } else if let Some(ch) = &parsed.audio_channels {
        push("Audio", format!("{ch} channels"));
    }
    if let Some(h) = &parsed.hdr {
        push("HDR", h.clone());
    }
    if let Some(s) = &parsed.subs {
        push("Subs", s.clone());
    }
    if let Some(v) = &parsed.version {
        push("Version", v.clone());
    }
    if let Some(v) = &parsed.group {
        push("Group", v.clone());
    }
    if let Some(v) = &parsed.service {
        push("Service", v.clone());
    }
    if let Some(v) = &parsed.container {
        push("Container", v.clone());
    }
    if let Some(v) = release::episode_label(&parsed) {
        push("Episodes", v);
    }
    if let Some(y) = parsed.year {
        push("Year", y.to_string());
    }
    if parsed.batch && !parsed.episodes.is_empty() {
        push("Batch", "Yes".to_owned());
    }
    push("Published", date_short(entry.time));
    window.set_feed_detail_fields(ModelRc::new(Rc::new(VecModel::from(fields))));
}

/// Composite list key: the entry key is only unique per feed.
fn feed_row_key(feed_id: &str, entry_key: &str) -> String {
    format!("{feed_id}\x1f{entry_key}")
}

fn split_feed_row_key(key: &str) -> Option<(&str, &str)> {
    key.split_once('\x1f')
}

fn update_feed_panel(window: &Main, store: &Store) -> Result<(), String> {
    let feeds = store.load_feeds().map_err(|e| e.to_string())?;
    let rules = store.load_rules().map_err(|e| e.to_string())?;
    let caches = store.load_all_entry_caches().map_err(|e| e.to_string())?;
    let read = store.load_read().map_err(|e| e.to_string())?;
    let counts: HashMap<String, usize> = caches
        .iter()
        .map(|(id, list)| (id.clone(), list.len()))
        .collect();
    let unread_total: usize = caches
        .iter()
        .map(|(id, list)| {
            let seen: std::collections::HashSet<&str> = read
                .get(id)
                .map(|v| v.iter().map(String::as_str).collect())
                .unwrap_or_default();
            list.iter()
                .filter(|e| !seen.contains(e.key.as_str()))
                .count()
        })
        .sum();
    let mut selected_id = window.get_selected_feed_id().to_string();
    if !selected_id.is_empty()
        && selected_id != "all"
        && selected_id != "unread"
        && !feeds.iter().any(|f| f.id == selected_id)
    {
        selected_id.clear();
    }
    if selected_id.is_empty() {
        selected_id = "all".to_owned();
    }
    if window.get_selected_feed_id().as_str() != selected_id {
        window.set_selected_feed_id(selected_id.clone().into());
    }
    window.set_unread_count(unread_total as i32);
    refresh_shows(window, store);
    set_search_tag_options(window, store);
    let mut providers = vec![FeedProviderRow {
        id: "all".into(),
        title: "All".into(),
        subtitle: commands::feed_count(feeds.len()).into(),
        count: counts.values().sum::<usize>().to_string().into(),
    }];
    providers.extend(feeds.iter().map(|f| FeedProviderRow {
        id: f.id.clone().into(),
        title: feed_display_title(f).into(),
        subtitle: format!("{} · {}", feed_host(&f.url), smart_summary(f)).into(),
        count: counts.get(&f.id).copied().unwrap_or(0).to_string().into(),
    }));
    window.set_feed_providers(ModelRc::new(Rc::new(VecModel::from(providers))));

    // Gather (feed, entry) pairs for the current view, newest first.
    let query = window.get_feed_item_query().to_string();
    let unread_only = window.get_feed_view() == 4 || selected_id == "unread";
    let series = store.load_series().map_err(|e| e.to_string())?;
    let picks = store.load_picks().map_err(|e| e.to_string())?;
    let decisions = store.load_decisions().unwrap_or_default();
    let now = rss::now_unix();
    let mut scoped: Vec<(&Feed, &CachedEntry)> = Vec::new();
    for (feed_id, list) in &caches {
        let Some(feed) = feeds.iter().find(|f| &f.id == feed_id) else {
            continue;
        };
        if selected_id != "all" && selected_id != "unread" && feed_id != &selected_id {
            continue;
        }
        for entry in list {
            if !rules::all_words_hit(&entry.title, &query) {
                continue;
            }
            if unread_only
                && read
                    .get(feed_id)
                    .is_some_and(|v| v.iter().any(|k| k == &entry.key))
            {
                continue;
            }
            scoped.push((feed, entry));
        }
    }
    scoped.sort_by(|a, b| {
        b.1.time
            .cmp(&a.1.time)
            .then_with(|| a.1.title.cmp(&b.1.title))
    });
    let (view_title, view_subtitle) = if selected_id == "all" {
        ("All feeds".to_owned(), commands::feed_count(feeds.len()))
    } else if selected_id == "unread" {
        (
            format!("Unread ({unread_total})"),
            "across all feeds".to_owned(),
        )
    } else if let Some(feed) = feeds.iter().find(|f| f.id == selected_id) {
        (
            feed_display_title(feed),
            format!("{} · {}", feed.url, smart_summary(feed)),
        )
    } else {
        (String::new(), String::new())
    };
    if feeds.iter().all(|f| f.id != selected_id) && selected_id != "all" && selected_id != "unread"
    {
        window.set_feed_current_title("".into());
        window.set_feed_current_subtitle("".into());
        window.set_feed_items(ModelRc::new(Rc::new(VecModel::from(
            Vec::<FeedItemRow>::new(),
        ))));
        window.set_selected_feed_entry("".into());
        clear_feed_detail(window);
        return Ok(());
    }
    let mut selected_key = window.get_selected_feed_entry().to_string();
    if !scoped
        .iter()
        .any(|(f, e)| feed_row_key(&f.id, &e.key) == selected_key)
    {
        selected_key = scoped
            .first()
            .map(|(f, e)| feed_row_key(&f.id, &e.key))
            .unwrap_or_default();
        window.set_selected_feed_entry(selected_key.clone().into());
    }
    window.set_feed_current_title(view_title.into());
    window.set_feed_current_subtitle(view_subtitle.into());
    let status_of = |feed: &Feed, entry: &CachedEntry| {
        let hit = rules::matching_rule_name(&rules, feed, &entry.title);
        following::item_status_with_record(
            &series,
            &feed.url,
            &picks,
            &entry.title,
            hit.as_deref(),
            now,
            decisions.get(&feed.id, &entry.key),
        )
    };
    let rows: Vec<FeedItemRow> = scoped
        .iter()
        .map(|(f, e)| {
            let badges = badge_line(&e.title);
            let status = status_of(f, e);
            let (chips, more) = row_chips(&e.title);
            let is_read = read
                .get(&f.id)
                .is_some_and(|v| v.iter().any(|k| k == &e.key));
            FeedItemRow {
                key: feed_row_key(&f.id, &e.key).into(),
                feed_id: f.id.clone().into(),
                link: e.link.clone().into(),
                title: e.title.clone().into(),
                display: status
                    .show
                    .clone()
                    .unwrap_or_else(|| e.title.clone())
                    .into(),
                badges: if badges.is_empty() {
                    "unparsed".into()
                } else {
                    badges.into()
                },
                meta: date_short(e.time).into(),
                unread: !is_read,
                chips_total: chips.last().map(|c| c.end).unwrap_or(0),
                chips: ModelRc::new(Rc::new(VecModel::from(chips))),
                more: more.into(),
                show: status.show.unwrap_or_default().into(),
                series_id: status.series_id.unwrap_or_default().into(),
                followed: status.followed,
            }
        })
        .collect();
    window.set_feed_items(ModelRc::new(Rc::new(VecModel::from(rows))));
    match scoped
        .iter()
        .find(|(f, e)| feed_row_key(&f.id, &e.key) == selected_key)
    {
        Some((feed, entry)) => set_feed_detail(window, feed, entry, &status_of(feed, entry)),
        None => clear_feed_detail(window),
    }
    refresh_search_facets(window, store);
    Ok(())
}

fn rule_form_value(saved: &str) -> String {
    if saved.trim().is_empty() {
        "Any".to_owned()
    } else {
        saved.to_owned()
    }
}

fn clearing_any(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("any") {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

/// Ordered (category, value) facet options for tick boxes.
fn facet_option_pairs(options: &rules::FacetOptions) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (category, values) in [
        ("Resolution", &options.resolutions),
        ("Video", &options.video_codecs),
        ("Audio", &options.audio_codecs),
        ("Source", &options.sources),
        ("Group", &options.groups),
    ] {
        for value in values {
            out.push((category.to_owned(), value.clone()));
        }
    }
    out
}

/// Rebuild facet rows seeded from `ticks` (rule fields), ignoring old UI state.
fn facet_rows_with_ticks(
    options: &rules::FacetOptions,
    ticks: &[(String, String)],
) -> Vec<FacetRow> {
    let mut pairs = facet_option_pairs(options);
    for (category, value) in ticks {
        if !pairs
            .iter()
            .any(|(c, v)| c == category && v.eq_ignore_ascii_case(value))
        {
            pairs.push((category.clone(), value.clone()));
        }
    }
    pairs
        .into_iter()
        .enumerate()
        .map(|(index, (category, value))| {
            let checked = ticks
                .iter()
                .any(|(c, v)| c == &category && v.eq_ignore_ascii_case(&value));
            FacetRow {
                index: index as i32,
                category: category.into(),
                value: value.into(),
                checked,
            }
        })
        .collect()
}

/// Rebuild facet rows, keeping ticks for options that still exist.
fn facet_rows_with_checks(
    options: &rules::FacetOptions,
    prev: &[(String, String, bool)],
) -> Vec<FacetRow> {
    let mut pairs = facet_option_pairs(options);
    for (category, value, on) in prev {
        if *on
            && !pairs
                .iter()
                .any(|(c, v)| c == category && v.eq_ignore_ascii_case(value))
        {
            pairs.push((category.clone(), value.clone()));
        }
    }
    pairs
        .into_iter()
        .enumerate()
        .map(|(index, (category, value))| {
            let checked = prev
                .iter()
                .any(|(c, v, on)| *on && c == &category && v.eq_ignore_ascii_case(&value));
            FacetRow {
                index: index as i32,
                category: category.into(),
                value: value.into(),
                checked,
            }
        })
        .collect()
}

/// Tick-box state back into a rule filter for search narrowing.
fn facet_filter_from_rows(rows: &[FacetRow]) -> FacetFilter {
    let mut filter = FacetFilter::default();
    for row in rows.iter().filter(|r| r.checked) {
        let value: String = row.value.to_string();
        match row.category.as_str() {
            "Resolution" => filter.resolutions.push(value),
            "Video" => filter.video_codecs.push(value),
            "Audio" => filter.audio_codecs.push(value),
            "Source" => filter.sources.push(value),
            "Group" => filter.groups.push(value),
            _ => {}
        }
    }
    filter
}

/// Search-tab facet options across all cached titles, preserving ticks.
fn refresh_search_facets(window: &Main, store: &Store) {
    let titles: Vec<String> = store
        .load_all_entry_caches()
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(_, list)| list.into_iter().map(|e| e.title))
        .collect();
    let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
    let prev: Vec<(String, String, bool)> = window
        .get_search_facets()
        .iter()
        .map(|r| (r.category.to_string(), r.value.to_string(), r.checked))
        .collect();
    window.set_search_facets(ModelRc::new(Rc::new(VecModel::from(
        facet_rows_with_checks(&rules::facets_from_titles(&refs), &prev),
    ))));
}

/// Rule the editor currently describes (unsaved edits included), for the
/// live preview. Feed scope comes from the checklist; empty means all.
fn working_rule_from_editor(window: &Main, feed_ids: Vec<String>) -> DownloadRule {
    let mut rule = DownloadRule::new("preview");
    rule.show = window.get_dl_show().to_string();
    rule.episodes = window.get_dl_episodes().to_string();
    rule.must = window.get_dl_must().to_string();
    rule.must_not = window.get_dl_must_not().to_string();
    rule.rule_dir = window.get_dl_dir().to_string();
    rule.min_quality = clearing_any(window.get_dl_min_quality().as_str());
    rule.resolution = clearing_any(window.get_dl_resolution().as_str());
    rule.source = clearing_any(window.get_dl_source().as_str());
    rule.video_codec = clearing_any(window.get_dl_video().as_str());
    rule.audio_codec = clearing_any(window.get_dl_audio().as_str());
    rule.version = clearing_any(window.get_dl_version().as_str());
    rule.group = window.get_dl_group().to_string();
    rule.use_regex = window.get_dl_use_regex();
    rule.ignore_days = window
        .get_dl_ignore_days()
        .as_str()
        .trim()
        .parse()
        .unwrap_or(0);
    rule.layout = rules::RuleLayout::from_key(window.get_dl_layout().as_str());
    rule.feed_ids = feed_ids;
    rule
}

fn checked_dl_feed_ids(window: &Main) -> Vec<String> {
    window
        .get_dl_feeds()
        .iter()
        .filter(|r| r.checked)
        .map(|r| r.id.to_string())
        .collect()
}

/// Rebuild the preview list and show-name suggestions from the editor.
fn refresh_dl_preview(window: &Main, store: &Store) -> Result<(), String> {
    let feeds = store.load_feeds().map_err(|e| e.to_string())?;
    let caches = store.load_all_entry_caches().map_err(|e| e.to_string())?;
    let checked = checked_dl_feed_ids(window);
    let in_scope = |id: &str| checked.is_empty() || checked.iter().any(|c| c == id);
    let mut working = working_rule_from_editor(window, checked.clone());
    // A followed show takes resolution as a ceiling, not an exact value.
    let ceiling = window
        .get_dl_series()
        .then(|| std::mem::take(&mut working.resolution));
    let under_ceiling = |title: &str| {
        ceiling.as_deref().is_none_or(|max| {
            pixeltorrent::series::within_max_resolution(
                &clearing_any(max),
                &pixeltorrent::release::parse(title),
            )
        })
    };
    let mut rows: Vec<DlPreviewRow> = Vec::new();
    for feed in feeds.iter().filter(|f| in_scope(&f.id)) {
        let list = caches.iter().find(|(id, _)| id == &feed.id);
        let mut hits: Vec<&CachedEntry> = list
            .map(|(_, entries)| {
                entries
                    .iter()
                    .filter(|e| {
                        rules::title_matches_rule(&working, &e.title) && under_ceiling(&e.title)
                    })
                    .collect()
            })
            .unwrap_or_default();
        hits.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
        if hits.is_empty() {
            continue;
        }
        rows.push(DlPreviewRow {
            header: true,
            text: feed_display_title(feed).into(),
        });
        for hit in hits {
            if rows.len() >= 40 {
                break;
            }
            rows.push(DlPreviewRow {
                header: false,
                text: hit.title.clone().into(),
            });
        }
        if rows.len() >= 40 {
            break;
        }
    }
    window.set_dl_preview(ModelRc::new(Rc::new(VecModel::from(rows))));
    // Show-name suggestions from parsed titles in scope.
    let titles: Vec<&str> = caches
        .iter()
        .filter(|(id, _)| in_scope(id))
        .flat_map(|(_, list)| list.iter().map(|e| e.title.as_str()))
        .collect();
    let query = working.show.trim().to_lowercase();
    let mut suggest: Vec<String> = rules::facets_from_titles(&titles)
        .shows
        .into_iter()
        .filter(|s| query.is_empty() || s.to_lowercase().contains(&query))
        .take(8)
        .collect();
    if suggest.len() == 1 && suggest[0].eq_ignore_ascii_case(working.show.trim()) {
        suggest.clear();
    }
    window.set_dl_suggest(ModelRc::new(Rc::new(VecModel::from(
        suggest
            .into_iter()
            .map(|s| s.into())
            .collect::<Vec<slint::SharedString>>(),
    ))));
    Ok(())
}

/// Facet options from the titles in the rule's feed scope. `seed` replaces
/// the previous ticks (rule load); None keeps them for the same rule.
fn rebuild_dl_facets_with(
    window: &Main,
    store: &Store,
    seed: Option<&[(String, String)]>,
) -> Result<(), String> {
    let checked = checked_dl_feed_ids(window);
    let in_scope = |id: &str| checked.is_empty() || checked.iter().any(|c| c == id);
    let titles: Vec<String> = store
        .load_all_entry_caches()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(id, _)| in_scope(id))
        .flat_map(|(_, list)| list.into_iter().map(|e| e.title))
        .collect();
    let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
    let options = rules::facets_from_titles(&refs);
    let rows = match seed {
        Some(ticks) => facet_rows_with_ticks(&options, ticks),
        None => {
            let prev: Vec<(String, String, bool)> = window
                .get_dl_facets()
                .iter()
                .map(|r| (r.category.to_string(), r.value.to_string(), r.checked))
                .collect();
            facet_rows_with_checks(&options, &prev)
        }
    };
    set_dl_facet_rows(window, rows);
    Ok(())
}

/// Publish the tick state and the same options laid out as bubble rows.
fn set_dl_facet_rows(window: &Main, rows: Vec<FacetRow>) {
    // Chips per category wrap onto extra lines inside this budget (px).
    const BUDGET: usize = 360;
    let mut lines: Vec<FacetLine> = Vec::new();
    let mut categories: Vec<String> = Vec::new();
    for r in &rows {
        if !categories.iter().any(|c| c.as_str() == r.category.as_str()) {
            categories.push(r.category.to_string());
        }
    }
    for category in categories {
        let kind = match category.as_str() {
            "Resolution" => "resolution",
            "Video" => "video",
            "Audio" => "audio",
            "Source" => "source",
            _ => "other",
        };
        let mut line: Vec<FacetRow> = Vec::new();
        let mut used = 0usize;
        let mut first = true;
        let mut flush = |line: &mut Vec<FacetRow>, first: &mut bool| {
            if line.is_empty() {
                return;
            }
            lines.push(FacetLine {
                label: if *first {
                    category.clone().into()
                } else {
                    "".into()
                },
                kind: kind.into(),
                chips: ModelRc::new(Rc::new(VecModel::from(std::mem::take(line)))),
            });
            *first = false;
        };
        for r in rows
            .iter()
            .filter(|r| r.category.as_str() == category.as_str())
        {
            let width = r.value.chars().count() * 13 / 2 + 22;
            if !line.is_empty() && used + width > BUDGET {
                flush(&mut line, &mut first);
                used = 0;
            }
            used += width;
            line.push(r.clone());
        }
        flush(&mut line, &mut first);
    }
    window.set_dl_facet_lines(ModelRc::new(Rc::new(VecModel::from(lines))));
    window.set_dl_facets(ModelRc::new(Rc::new(VecModel::from(rows))));
}

fn rebuild_dl_facets(window: &Main, store: &Store) -> Result<(), String> {
    rebuild_dl_facets_with(window, store, None)
}

/// History snapshot for the Episodes dialog, in the form the missing
/// computation needs: records, or why they could not be read.
enum MissingInput {
    Records(Vec<pixeltorrent::history::EpisodeRecord>),
    Unreadable(String),
}

fn missing_input_of(
    entry: pixeltorrent::store::EpisodeHistoryEntry,
    series_id: &str,
) -> (
    Result<Vec<pixeltorrent::history::EpisodeRecord>, commands::CmdError>,
    MissingInput,
) {
    use pixeltorrent::store::EpisodeHistoryEntry;
    match entry {
        EpisodeHistoryEntry::Loaded(history) => {
            let recs: Vec<pixeltorrent::history::EpisodeRecord> =
                history.for_series(series_id).into_iter().cloned().collect();
            (Ok(recs.clone()), MissingInput::Records(recs))
        }
        EpisodeHistoryEntry::Missing => (Ok(Vec::new()), MissingInput::Records(Vec::new())),
        EpisodeHistoryEntry::Unreadable(e) => {
            let msg = format!(
                "Download history could not be read ({e}); missing episodes are not shown."
            );
            (Err(e.into()), MissingInput::Unreadable(msg))
        }
    }
}

/// All engine jobs with their error text when in Error, read under the
/// engine lock by the dialog/count loaders and the poll.
fn jobs_snapshot(engine: &Engine<PeerSession>) -> Vec<pixeltorrent::missing::JobSnap> {
    pixeltorrent::missing::jobs_snapshot(&engine.jobs())
}

/// The only writer of the Episodes-button badge counts: applies only
/// under the load's token while that show is still selected.
fn apply_badge_counts(
    w: &Main,
    shared: &Arc<Shared>,
    token: u64,
    series_id: &str,
    result: &pixeltorrent::missing::MissingResult,
) {
    let selected = w.get_dl_selected_id().to_string();
    let applies = {
        let guard = lock_dialog_guard(shared);
        guard.badge_applies(token, selected.strip_prefix(DL_SERIES_PREFIX), series_id)
    };
    if applies {
        w.set_dl_missing_count(result.count() as i32);
        w.set_dl_failed_count(result.failed_count() as i32);
    }
}

fn spawn_episode_dialog(
    weak: slint::Weak<Main>,
    shared: Arc<Shared>,
    series_id: String,
    open_dialog: bool,
) {
    // Claim this load synchronously with a fresh token from the guard:
    // if the user opens another show's dialog or closes this one
    // meanwhile (both bump the token), the late result below is dropped
    // instead of overwriting the current dialog or reopening a closed one.
    let load_token = {
        let mut guard = lock_dialog_guard(&shared);
        if open_dialog {
            Some(guard.opened(&series_id))
        } else {
            guard.refresh(&series_id)
        }
    };
    let Some(load_token) = load_token else { return };
    if let Some(w) = weak.upgrade() {
        w.set_episode_history_series_id(series_id.clone().into());
    }
    std::thread::spawn(move || {
        // Sync and snapshots run here, never on the UI thread. Locks are
        // released before file checks and the missing computation.
        let (title, series_opt, feeds, caches, snapshot, missing_input, sync_warning, jobs) = {
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let series_opt = store
                .load_series()
                .ok()
                .and_then(|list| list.into_iter().find(|s| s.id == series_id));
            let feeds = store.load_feeds().unwrap_or_default();
            let caches = store.load_all_entry_caches().unwrap_or_default();
            let jobs = jobs_snapshot(&engine);
            // History part comes from the shared lib snapshot (sync +
            // records + warnings); an unreadable file still opens the
            // dialog with the Missing note instead of a flagged list.
            let (title, snapshot, missing_input, sync_warning) =
                match commands::episode_history_dialog_snapshot(&engine, &store, &series_id) {
                    Ok(data) => {
                        let warning = match (&data.sync_warning, &data.recovery_warning) {
                            (Some(s), Some(r)) => Some(format!("{s} {r}")),
                            (Some(s), None) => Some(s.clone()),
                            (None, Some(r)) => Some(r.clone()),
                            (None, None) => None,
                        };
                        (
                            data.title,
                            Ok(data.records.clone()),
                            MissingInput::Records(data.records),
                            warning,
                        )
                    }
                    Err(e) => {
                        let title = series_opt
                            .as_ref()
                            .map(|s| s.title.clone())
                            .unwrap_or_else(|| series_id.clone());
                        let msg = format!(
                            "Download history could not be read ({}); missing episodes are not shown.",
                            e.message
                        );
                        (title, Err(e), MissingInput::Unreadable(msg), None)
                    }
                };
            (
                title,
                series_opt,
                feeds,
                caches,
                snapshot,
                missing_input,
                sync_warning,
                jobs,
            )
        };
        let rows_result = snapshot.map(|records| commands::episode_history_rows_from(&records));
        let missing_result = match (&series_opt, &missing_input) {
            (Some(s), MissingInput::Records(recs)) => {
                pixeltorrent::missing::compute_missing_with_jobs(s, &feeds, &caches, recs, &jobs)
            }
            (Some(_), MissingInput::Unreadable(msg)) => {
                pixeltorrent::missing::MissingResult::Unreadable(msg.clone())
            }
            (None, _) => pixeltorrent::missing::MissingResult::Episodes(Vec::new(), Vec::new()),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let applies = {
                let guard = lock_dialog_guard(&shared);
                guard.result_applies(load_token, &series_id)
            };
            if !applies {
                return;
            }
            use pixeltorrent::missing::{MissingResult, MissingStatus, SkipReason};
            apply_badge_counts(&w, &shared, load_token, &series_id, &missing_result);
            w.set_episode_history_title(title.into());
            w.set_episode_history_series_id(series_id.into());
            match &missing_result {
                MissingResult::Episodes(list, notes) => {
                    w.set_episode_missing_note(notes.join(" · ").into());
                    let rows: Vec<MissingEpisodeRow> = list
                        .iter()
                        .map(|e| {
                            let status = match e.status {
                                MissingStatus::Available => "Available to download",
                                MissingStatus::Unavailable => "Not in your feeds",
                                MissingStatus::Rejected => "In your feeds but not eligible",
                                MissingStatus::Waiting => "Waiting for a better release",
                                MissingStatus::Failed => "Download failed",
                                MissingStatus::FailedUpgrade => "Upgrade failed",
                                MissingStatus::Removed => "Removed before it finished",
                                MissingStatus::Skipped => match e.skip_reason {
                                    Some(SkipReason::UserSkipped) if e.is_pack() => "Dismissed",
                                    Some(SkipReason::UserSkipped) => "Skipped by you",
                                    Some(SkipReason::BeforeFollowStart) => {
                                        "Before your follow start"
                                    }
                                    _ => "Different numbering",
                                },
                            };
                            let releases: Vec<MissingReleaseRow> = e
                                .releases
                                .iter()
                                .map(|r| MissingReleaseRow {
                                    feed_id: r.feed_id.clone().into(),
                                    title: r.title.clone().into(),
                                    key: r.key.clone().into(),
                                    note: r.note.clone().into(),
                                    can_download: r.can_download,
                                })
                                .collect();
                            MissingEpisodeRow {
                                key: e.key.clone().into(),
                                label: e.label.clone().into(),
                                status: status.into(),
                                explanation: e.explanation.clone().into(),
                                user_skipped: e.skip_reason == Some(SkipReason::UserSkipped),
                                can_skip: e.can_skip(),
                                is_pack: e.is_pack(),
                                queued: e.queued_request,
                                failed_reason: e.failed_request.clone().unwrap_or_default().into(),
                                failed_job: e.failed_job.clone().unwrap_or_default().into(),
                                failed_title: e.failed_title.clone().into(),
                                releases: ModelRc::new(std::rc::Rc::new(VecModel::from(releases))),
                            }
                        })
                        .collect();
                    w.set_episode_missing_rows(ModelRc::new(std::rc::Rc::new(VecModel::from(
                        rows,
                    ))));
                }
                MissingResult::Unsure(msg) | MissingResult::Unreadable(msg) => {
                    w.set_episode_missing_rows(ModelRc::new(std::rc::Rc::new(VecModel::from(
                        Vec::new(),
                    ))));
                    w.set_episode_missing_note(msg.clone().into());
                }
            }
            match rows_result {
                Ok(rows) => {
                    let rows: Vec<EpisodeHistoryRow> = rows
                        .into_iter()
                        .map(|r| EpisodeHistoryRow {
                            episode: r.episode_keys.join(", ").into(),
                            release_title: r.release_title.into(),
                            group: r.group.into(),
                            quality: r.quality.into(),
                            date: detail_date(Some(r.added_at)).into(),
                            location: r.location.into(),
                            presence: r.presence_label.into(),
                            can_open: r.can_open,
                            open_path: r.open_path.into(),
                            open_reveal: r.open_reveal,
                            job_id: r.job_id.into(),
                            can_locate: r.can_locate,
                        })
                        .collect();
                    w.set_episode_history_rows(ModelRc::new(std::rc::Rc::new(VecModel::from(
                        rows,
                    ))));
                    if open_dialog {
                        w.set_episode_history_open(true);
                    }
                    if let Some(warning) = &sync_warning {
                        say(&w, &shared, warning.clone());
                    }
                }
                Err(e) => {
                    w.set_episode_history_rows(ModelRc::new(std::rc::Rc::new(VecModel::from(
                        Vec::new(),
                    ))));
                    if open_dialog {
                        w.set_episode_history_open(true);
                    }
                    say_cmd_error(&w, &shared, "episode history", &e);
                }
            }
        });
    });
}

fn spawn_missing_count(weak: slint::Weak<Main>, shared: Arc<Shared>, series_id: String) {
    let load_token = lock_dialog_guard(&shared).current();
    std::thread::spawn(move || {
        let snapshot = {
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let series_opt = store
                .load_series()
                .ok()
                .and_then(|list| list.into_iter().find(|s| s.id == series_id));
            let feeds = store.load_feeds().unwrap_or_default();
            let caches = store.load_all_entry_caches().unwrap_or_default();
            let entry = store.episode_history_entry();
            let (_, missing_input) = missing_input_of(entry, &series_id);
            let jobs = jobs_snapshot(&engine);
            (series_opt, feeds, caches, missing_input, jobs)
        };
        let (Some(s), feeds, caches, missing_input, jobs) = snapshot else {
            return;
        };
        let result = match &missing_input {
            MissingInput::Records(recs) => {
                pixeltorrent::missing::compute_missing_with_jobs(&s, &feeds, &caches, recs, &jobs)
            }
            MissingInput::Unreadable(msg) => {
                pixeltorrent::missing::MissingResult::Unreadable(msg.clone())
            }
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            apply_badge_counts(&w, &shared, load_token, &series_id, &result);
        });
    });
}

/// Load a stored rule into the editor, then rebuild scope UI + preview.
fn load_dl_editor(window: &Main, store: &Store, id: &str) -> Result<(), String> {
    if let Some(series_id) = id.strip_prefix(DL_SERIES_PREFIX) {
        return load_series_editor(window, store, series_id);
    }
    window.set_dl_note("".into());
    window.set_dl_series(false);
    window.set_dl_missing_count(0);
    window.set_dl_failed_count(0);
    let rules = store.load_rules().map_err(|e| e.to_string())?;
    let feeds = store.load_feeds().map_err(|e| e.to_string())?;
    let Some(rule) = rules.iter().find(|r| r.id == id) else {
        return Err("rule not found".to_owned());
    };
    window.set_dl_selected_id(rule.id.clone().into());
    window.set_dl_name(rule.name.clone().into());
    window.set_dl_show(rule.show.clone().into());
    window.set_dl_episodes(rule.episodes.clone().into());
    window.set_dl_must(rule.must.clone().into());
    window.set_dl_must_not(rule.must_not.clone().into());
    window.set_dl_dir(rule.rule_dir.clone().into());
    window.set_dl_min_quality(rule_form_value(&rule.min_quality).into());
    window.set_dl_resolution(rule_form_value(&rule.resolution).into());
    window.set_dl_source(rule_form_value(&rule.source).into());
    window.set_dl_video(rule_form_value(&rule.video_codec).into());
    window.set_dl_audio(rule_form_value(&rule.audio_codec).into());
    window.set_dl_version(rule_form_value(&rule.version).into());
    window.set_dl_group(rule.group.clone().into());
    window.set_dl_use_regex(rule.use_regex);
    window.set_dl_ignore_days(rule.ignore_days.to_string().into());
    window.set_dl_layout(rule.layout.as_key().into());
    window.set_dl_error("".into());
    let feed_rows: Vec<DlFeedRow> = feeds
        .iter()
        .map(|f| DlFeedRow {
            id: f.id.clone().into(),
            name: feed_display_title(f).into(),
            checked: rule.feed_ids.is_empty() || rule.feed_ids.iter().any(|x| x == &f.id),
        })
        .collect();
    window.set_dl_feeds(ModelRc::new(Rc::new(VecModel::from(feed_rows))));
    let ticks = commands::rule_facet_ticks(rule);
    rebuild_dl_facets_with(window, store, Some(&ticks))?;
    refresh_dl_preview(window, store)
}

const DL_NEW_RULE_ID: &str = "__new_rule__";
/// Followed shows are listed in the RSS Downloader under this id prefix.
const DL_SERIES_PREFIX: &str = "series:";

const DL_SERIES_NOTE: &str = "Followed show. Changes only apply to episodes not downloaded yet, so nothing you already have is fetched again. Resolution here is the highest accepted.";

/// Load a followed show into the rule editor.
fn load_series_editor(window: &Main, store: &Store, series_id: &str) -> Result<(), String> {
    let series = store.load_series().map_err(|e| e.to_string())?;
    let feeds = store.load_feeds().map_err(|e| e.to_string())?;
    let Some(s) = series.iter().find(|s| s.id == series_id) else {
        return Err("followed show not found".to_owned());
    };
    let p = &s.profile;
    window.set_dl_series(true);
    window.set_dl_missing_count(0);
    window.set_dl_failed_count(0);
    window.set_dl_selected_id(format!("{DL_SERIES_PREFIX}{}", s.id).into());
    window.set_dl_name(s.title.clone().into());
    window.set_dl_show(s.title.clone().into());
    window.set_dl_episodes("".into());
    window.set_dl_must("".into());
    window.set_dl_must_not("".into());
    window.set_dl_dir(s.folder.clone().into());
    window.set_dl_min_quality(rule_form_value(&p.min_quality).into());
    window.set_dl_resolution(rule_form_value(&p.max_resolution).into());
    window.set_dl_source(rule_form_value(&p.source).into());
    let strict_codec = !p.video_codec.trim().is_empty();
    window.set_dl_video_strict(strict_codec);
    let codec = if strict_codec {
        &p.video_codec
    } else {
        &p.preferred_codec
    };
    window.set_dl_video(rule_form_value(codec).into());
    window.set_dl_audio(rule_form_value(&p.audio_codec).into());
    window.set_dl_channels(rule_form_value(&p.preferred_channels).into());
    window.set_dl_version(rule_form_value(&p.version).into());
    window.set_dl_group(p.required_group.clone().into());
    let (preset_id, preset_name) = match &s.preset_id {
        Some(id) => (
            id.clone(),
            store
                .load_quality_presets()
                .unwrap_or_default()
                .into_iter()
                .find(|p| &p.id == id)
                .map(|p| p.name)
                .unwrap_or_default(),
        ),
        None => (String::new(), String::new()),
    };
    window.set_dl_preset_id(preset_id.into());
    window.set_dl_preset_name(preset_name.into());
    window.set_dl_preset_pending("".into());
    window.set_dl_preset_ask(false);
    dl_set_base_profile(window, &s.profile);
    window.set_dl_use_regex(false);
    window.set_dl_ignore_days("0".into());
    window.set_dl_layout("default".into());
    window.set_dl_error("".into());
    window.set_dl_note(DL_SERIES_NOTE.into());
    let feed_rows: Vec<DlFeedRow> = feeds
        .iter()
        .map(|f| DlFeedRow {
            id: f.id.clone().into(),
            name: feed_display_title(f).into(),
            checked: s.feed_urls.is_empty() || s.feed_urls.iter().any(|u| u == &f.url),
        })
        .collect();
    window.set_dl_feeds(ModelRc::new(Rc::new(VecModel::from(feed_rows))));
    rebuild_dl_facets_with(window, store, Some(&[]))?;
    refresh_dl_preview(window, store)
}

/// The followed editor's fields as a `SeriesEdit` draft (its single codec
/// field in the shown slot; folder/feeds left to the caller).
fn dl_edit_from_window(window: &Main) -> following::SeriesEdit {
    // The editor takes an OR list of resolutions; a followed show keeps the highest.
    let resolution = clearing_any(window.get_dl_resolution().as_str());
    following::SeriesEdit {
        max_resolution: resolution
            .split(',')
            .map(str::trim)
            .max_by_key(|r| pixeltorrent::series::resolution_rank(r))
            .unwrap_or_default()
            .to_owned(),
        min_quality: clearing_any(window.get_dl_min_quality().as_str()),
        source: clearing_any(window.get_dl_source().as_str()),
        video_codec: clearing_any(window.get_dl_video().as_str()),
        codec_strict: window.get_dl_video_strict(),
        preferred_codec: String::new(),
        audio_codec: clearing_any(window.get_dl_audio().as_str()),
        audio_channels: clearing_any(window.get_dl_channels().as_str()),
        version: clearing_any(window.get_dl_version().as_str()),
        group: window.get_dl_group().to_string().trim().to_owned(),
        folder: String::new(),
        feed_urls: Vec::new(),
    }
}

/// A `SeriesEdit` that writes exactly `p`'s codec pair (shown value in
/// `video_codec`, the other slot in `preferred_codec`).
fn dl_edit_from_profile(
    p: &pixeltorrent::series::QualityProfile,
    folder: String,
    feed_urls: Vec<String>,
) -> following::SeriesEdit {
    let strict = !p.video_codec.trim().is_empty();
    following::SeriesEdit {
        max_resolution: p.max_resolution.clone(),
        min_quality: p.min_quality.clone(),
        source: p.source.clone(),
        video_codec: if strict {
            p.video_codec.clone()
        } else {
            p.preferred_codec.clone()
        },
        codec_strict: strict,
        preferred_codec: if strict {
            p.preferred_codec.clone()
        } else {
            p.video_codec.clone()
        },
        audio_codec: p.audio_codec.clone(),
        audio_channels: p.preferred_channels.clone(),
        version: p.version.clone(),
        group: p.required_group.clone(),
        folder,
        feed_urls,
    }
}

/// Save the editor back onto the followed show it was loaded from.
fn save_series_editor(window: &Main, store: &Store) -> Result<String, commands::CmdError> {
    let selected = window.get_dl_selected_id().to_string();
    let series_id = selected.strip_prefix(DL_SERIES_PREFIX).unwrap_or_default();
    let feeds = store.load_feeds()?;
    let checked = checked_dl_feed_ids(window);
    let all_checked = feeds.iter().all(|f| checked.iter().any(|c| c == &f.id));
    if checked.is_empty() {
        return Err(commands::rule_feed_scope(&[], &[]).unwrap_err());
    }
    let feed_urls = if all_checked {
        Vec::new()
    } else {
        feeds
            .iter()
            .filter(|f| checked.iter().any(|c| c == &f.id))
            .map(|f| f.url.clone())
            .collect()
    };
    // Quality fields the user has not touched since the editor loaded keep
    // the latest stored values (a preset/manager edit made meanwhile must
    // not be overwritten by this save, nor unlink the show).
    let base = dl_base_profile(window);
    // Missing stored show: fall back to the baseline (edit_series below
    // reports it properly).
    let stored_profile = store
        .load_series()?
        .into_iter()
        .find(|s| s.id == series_id)
        .map(|s| s.profile);
    let stored = stored_profile
        .clone()
        .or_else(|| base.clone())
        .unwrap_or_default();
    let baseline = base.clone().unwrap_or_else(|| stored.clone());
    let profile = following::edited_profile(&stored, &baseline, &dl_edit_from_window(window));
    let edit = dl_edit_from_profile(&profile, window.get_dl_dir().to_string(), feed_urls);
    following::edit_series(store, series_id, &edit)?;
    Ok(selected)
}

/// Quality presets (PT-07): conversion between the manager form / followed
/// editor fields and `QualityProfile`, plus model refreshes.
fn qp_batch_label(batch: pixeltorrent::series::BatchPolicy) -> &'static str {
    match batch {
        pixeltorrent::series::BatchPolicy::Skip => "Skip",
        pixeltorrent::series::BatchPolicy::Prefer => "Prefer",
        pixeltorrent::series::BatchPolicy::Only => "Only",
    }
}

fn qp_split(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

fn qp_set_fields(window: &Main, p: &pixeltorrent::series::QualityProfile) {
    window.set_qp_min_quality(rule_form_value(&p.min_quality).into());
    window.set_qp_resolution(rule_form_value(&p.max_resolution).into());
    window.set_qp_source(rule_form_value(&p.source).into());
    window.set_qp_video(rule_form_value(&p.video_codec).into());
    window.set_qp_video_preferred(rule_form_value(&p.preferred_codec).into());
    window.set_qp_audio(rule_form_value(&p.audio_codec).into());
    window.set_qp_channels(rule_form_value(&p.preferred_channels).into());
    window.set_qp_version(rule_form_value(&p.version).into());
    window.set_qp_group(p.required_group.clone().into());
    window.set_qp_preferred_groups(p.preferred_groups.join(", ").into());
    window.set_qp_avoided_groups(p.avoided_groups.join(", ").into());
    window.set_qp_wait_hours(if p.wait_hours == 0 {
        "".into()
    } else {
        p.wait_hours.to_string().into()
    });
    window.set_qp_batch(qp_batch_label(p.batch).into());
}

fn qp_profile_from_window(window: &Main) -> Result<pixeltorrent::series::QualityProfile, String> {
    let wait_raw = window.get_qp_wait_hours().to_string();
    let wait_hours: u64 = if wait_raw.trim().is_empty() {
        0
    } else {
        wait_raw
            .trim()
            .parse()
            .map_err(|_| "Wait hours must be a whole number (or left empty).".to_owned())?
    };
    let batch = pixeltorrent::series::BatchPolicy::from_label(window.get_qp_batch().as_str())
        .ok_or_else(|| "Unknown batch choice.".to_owned())?;
    // Both codec fields are kept exactly as shown; neither clears the other.
    let video_codec = clearing_any(window.get_qp_video().as_str());
    let preferred_codec = clearing_any(window.get_qp_video_preferred().as_str());
    Ok(pixeltorrent::series::QualityProfile {
        min_quality: clearing_any(window.get_qp_min_quality().as_str()),
        source: clearing_any(window.get_qp_source().as_str()),
        video_codec,
        preferred_codec,
        preferred_channels: clearing_any(window.get_qp_channels().as_str()),
        audio_codec: clearing_any(window.get_qp_audio().as_str()),
        version: clearing_any(window.get_qp_version().as_str()),
        required_group: window.get_qp_group().to_string().trim().to_owned(),
        preferred_groups: qp_split(window.get_qp_preferred_groups().as_str()),
        avoided_groups: qp_split(window.get_qp_avoided_groups().as_str()),
        wait_hours,
        batch,
        max_resolution: clearing_any(window.get_qp_resolution().as_str()),
    })
}

/// The follow editor's current quality fields as a profile, seeded from the
/// show it was loaded from (for "Save as preset").
fn qp_profile_from_dl_editor(
    window: &Main,
    store: &Store,
) -> Result<pixeltorrent::series::QualityProfile, String> {
    let selected = window.get_dl_selected_id().to_string();
    let series_id = selected.strip_prefix(DL_SERIES_PREFIX).unwrap_or_default();
    let stored = store
        .load_series()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|s| s.id == series_id)
        .map(|s| s.profile)
        .ok_or_else(|| "followed show not found".to_owned())?;
    // Same merge as saving: untouched fields keep the stored values, and
    // both codec fields survive unless the draft actually changed them.
    let baseline = dl_base_profile(window).unwrap_or_else(|| stored.clone());
    Ok(following::edited_profile(
        &stored,
        &baseline,
        &dl_edit_from_window(window),
    ))
}

fn qp_new_form(window: &Main) {
    window.set_qp_custom(true);
    window.set_qp_close_ask(false);
    window.set_qp_selected_id("".into());
    window.set_qp_name("".into());
    qp_set_fields(window, &pixeltorrent::series::QualityProfile::default());
    window.set_qp_confirm_text("".into());
    window.set_qp_confirm_delete(false);
    window.set_qp_confirm_ids("".into());
    window.set_qp_staged_count(0);
    window.set_qp_error("".into());
}

fn qp_select_preset(window: &Main, store: &Store, id: &str) -> Result<(), String> {
    let presets = commands::list_quality_presets(store).map_err(|e| e.message)?;
    let Some(preset) = presets.iter().find(|p| p.id == id) else {
        return Err("That preset no longer exists.".to_owned());
    };
    window.set_qp_custom(false);
    window.set_qp_close_ask(false);
    window.set_qp_selected_id(id.into());
    window.set_qp_name(preset.name.clone().into());
    qp_set_fields(window, &preset.profile);
    window.set_qp_confirm_text("".into());
    window.set_qp_confirm_delete(false);
    window.set_qp_confirm_ids("".into());
    window.set_qp_error("".into());
    refresh_quality_presets(window, store)
}

/// Rebuild the preset list, the assign tick list and the editor selector from
/// the store. Errors surface to the caller.
fn refresh_quality_presets(window: &Main, store: &Store) -> Result<(), String> {
    let load = store.quality_presets_load();
    if let Some(warning) = &load.warning {
        window.set_qp_note(warning.clone().into());
    }
    // Damaged state persists across refreshes until repaired; opening the
    // manager never clears it.
    let (damaged_text, damaged_recovered) = match &load.entry {
        pixeltorrent::store::QualityPresetsEntry::Recovered(_) => (
            "The preset file is damaged. The older backup copy is in use, and editing is paused until you choose below. Shows keep working with their saved values."
                .to_owned(),
            true,
        ),
        pixeltorrent::store::QualityPresetsEntry::Unreadable(_) => (
            "The preset file is damaged and no readable copy exists. Editing is paused until you choose below. Shows keep working with their saved values."
                .to_owned(),
            false,
        ),
        _ => (String::new(), false),
    };
    window.set_qp_damaged_text(damaged_text.into());
    window.set_qp_damaged_recovered(damaged_recovered);
    let presets = match load.entry {
        pixeltorrent::store::QualityPresetsEntry::Missing => Vec::new(),
        pixeltorrent::store::QualityPresetsEntry::Loaded(v)
        | pixeltorrent::store::QualityPresetsEntry::Recovered(v) => v,
        pixeltorrent::store::QualityPresetsEntry::Unreadable(_) => Vec::new(),
    };
    let series = store.load_series().map_err(|e| format!("series: {e}"))?;
    let rows: Vec<QualityPresetRow> = presets
        .iter()
        .map(|p| QualityPresetRow {
            id: p.id.clone().into(),
            name: p.name.clone().into(),
            shows: pixeltorrent::quality_presets::linked_count(&series, &p.id) as i32,
        })
        .collect();
    if let Some(model) = changed_model(window.get_qp_presets(), rows) {
        window.set_qp_presets(model);
    }
    let selected = window.get_qp_selected_id().to_string();
    let custom = window.get_qp_custom();
    let show_rows: Vec<PresetShowRow> = series
        .iter()
        .map(|s| {
            let linked = !custom && s.preset_id.as_deref() == Some(selected.as_str());
            PresetShowRow {
                id: s.id.clone().into(),
                title: s.title.clone().into(),
                linked,
                pending: linked,
            }
        })
        .collect();
    if let Some(model) = changed_model(window.get_qp_shows(), show_rows) {
        window.set_qp_shows(model);
        // The old tick boxes are gone; the dialog needs the focus for Esc.
        window.set_qp_focus_pending(window.get_qp_open());
    }
    window.set_qp_staged_count(0);
    // Keep the followed editor's selector in step when it shows a series.
    let dl_selected = window.get_dl_selected_id().to_string();
    if let Some(series_id) = dl_selected.strip_prefix(DL_SERIES_PREFIX) {
        if let Some(s) = series.iter().find(|s| s.id == series_id) {
            let (pid, pname) = match &s.preset_id {
                Some(id) => (
                    id.clone(),
                    presets
                        .iter()
                        .find(|p| &p.id == id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                ),
                None => (String::new(), String::new()),
            };
            window.set_dl_preset_id(pid.into());
            window.set_dl_preset_name(pname.into());
            qp_refresh_dl_untouched(window, s);
        }
    }
    Ok(())
}

/// Stage one show's tick; nothing is saved until Apply.
fn qp_stage_show(window: &Main, series_id: &str, on: bool) {
    // In place: a rebuilt list drops the tick box that has the keyboard focus.
    let rows = window.get_qp_shows();
    let found = rows.iter().enumerate().find(|(_, r)| r.id == series_id);
    if let Some((i, mut row)) = found {
        row.pending = on;
        rows.set_row_data(i, row);
    }
    let count = rows.iter().filter(|r| r.pending != r.linked).count() as i32;
    window.set_qp_staged_count(count);
}

fn qp_report(window: &Main, e: &str) {
    window.set_qp_error(e.to_owned().into());
    report_error(window, "quality preset failed", e.to_owned());
}

/// The show profile as loaded into the followed editor (`dl-base-profile`).
fn dl_base_profile(window: &Main) -> Option<pixeltorrent::series::QualityProfile> {
    serde_json::from_str(window.get_dl_base_profile().as_str()).ok()
}

fn dl_set_base_profile(window: &Main, p: &pixeltorrent::series::QualityProfile) {
    if let Ok(json) = serde_json::to_string(p) {
        window.set_dl_base_profile(json.into());
    }
}

/// Whether the editor's single codec field still shows the baseline pair's
/// active slot (and the strict toggle still matches its shape).
fn dl_codec_untouched(window: &Main, base: &pixeltorrent::series::QualityProfile) -> bool {
    let shown = clearing_any(window.get_dl_video().as_str());
    let strict = window.get_dl_video_strict();
    let slot_ok = if strict {
        shown == base.video_codec
    } else {
        shown == base.preferred_codec
    };
    slot_ok
        && (strict == !base.video_codec.trim().is_empty()
            || (base.video_codec.trim().is_empty() && base.preferred_codec.trim().is_empty()))
}

/// Set only the followed editor's quality fields from a profile (never its
/// folder, feeds, or other fields).
fn qp_set_dl_quality(window: &Main, p: &pixeltorrent::series::QualityProfile) {
    window.set_dl_min_quality(rule_form_value(&p.min_quality).into());
    window.set_dl_resolution(rule_form_value(&p.max_resolution).into());
    window.set_dl_source(rule_form_value(&p.source).into());
    let strict = !p.video_codec.trim().is_empty();
    window.set_dl_video_strict(strict);
    window.set_dl_video(
        rule_form_value(if strict {
            &p.video_codec
        } else {
            &p.preferred_codec
        })
        .into(),
    );
    window.set_dl_audio(rule_form_value(&p.audio_codec).into());
    window.set_dl_channels(rule_form_value(&p.preferred_channels).into());
    window.set_dl_version(rule_form_value(&p.version).into());
    window.set_dl_group(p.required_group.clone().into());
}

/// Refresh quality fields the user has not touched in the followed editor
/// from the latest stored show, so a later save cannot write stale values
/// back over a manager/preset edit. Touched fields keep the user's values;
/// the baseline then advances to the stored profile.
fn qp_refresh_dl_untouched(window: &Main, stored: &pixeltorrent::series::Series) {
    let Some(base) = dl_base_profile(window) else {
        return;
    };
    let p = &stored.profile;
    if clearing_any(window.get_dl_min_quality().as_str()) == base.min_quality {
        window.set_dl_min_quality(rule_form_value(&p.min_quality).into());
    }
    if clearing_any(window.get_dl_resolution().as_str()) == base.max_resolution {
        window.set_dl_resolution(rule_form_value(&p.max_resolution).into());
    }
    if clearing_any(window.get_dl_source().as_str()) == base.source {
        window.set_dl_source(rule_form_value(&p.source).into());
    }
    if clearing_any(window.get_dl_audio().as_str()) == base.audio_codec {
        window.set_dl_audio(rule_form_value(&p.audio_codec).into());
    }
    if clearing_any(window.get_dl_channels().as_str()) == base.preferred_channels {
        window.set_dl_channels(rule_form_value(&p.preferred_channels).into());
    }
    if clearing_any(window.get_dl_version().as_str()) == base.version {
        window.set_dl_version(rule_form_value(&p.version).into());
    }
    if window.get_dl_group().to_string().trim() == base.required_group {
        window.set_dl_group(p.required_group.clone().into());
    }
    if dl_codec_untouched(window, &base) {
        let strict = !p.video_codec.trim().is_empty();
        window.set_dl_video_strict(strict);
        window.set_dl_video(
            rule_form_value(if strict {
                &p.video_codec
            } else {
                &p.preferred_codec
            })
            .into(),
        );
    }
    dl_set_base_profile(window, p);
}

/// Whether the followed editor's quality fields differ from `stored`,
/// judged by the same lib merge the save uses.
fn dl_quality_edited(window: &Main, stored: &pixeltorrent::series::QualityProfile) -> bool {
    let baseline = dl_base_profile(window).unwrap_or_else(|| stored.clone());
    following::draft_differs(stored, &baseline, &dl_edit_from_window(window))
}

/// Assign/unlink a preset for one show through the command layer, then copy
/// the result into the editor (quality fields only, never folder/feeds).
/// Unlinking keeps the editor's current field values.
fn dl_do_assign(
    window: &Main,
    store: &Store,
    series_id: &str,
    preset_id: &str,
) -> Result<(), String> {
    if preset_id.is_empty() {
        commands::unlink_quality_preset(store, series_id).map_err(|e| e.message)?;
    } else {
        commands::assign_quality_preset(
            store,
            preset_id,
            std::slice::from_ref(&series_id.to_owned()),
        )
        .map_err(|e| e.message)?;
        let fresh = store
            .load_series()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|s| s.id == series_id);
        if let Some(s) = fresh {
            qp_set_dl_quality(window, &s.profile);
            dl_set_base_profile(window, &s.profile);
        }
    }
    refresh_quality_presets(window, store)
}

/// Whether a preset confirmation is pending; mutating manager actions are
/// blocked while one is open.
fn qp_confirm_open(window: &Main) -> bool {
    !window.get_qp_confirm_text().is_empty()
}

fn qp_blocked(window: &Main) -> bool {
    if qp_confirm_open(window) {
        window.set_qp_note(
            "Finish or cancel the pending change above first; nothing else can change until you do."
                .into(),
        );
        true
    } else {
        false
    }
}

/// Whether the open manager form holds typed or staged changes not saved yet.
fn qp_dirty(window: &Main, store: &Store) -> bool {
    let staged = window.get_qp_staged_count().max(0) as usize;
    if staged > 0 {
        return true;
    }
    let Ok(profile) = qp_profile_from_window(window) else {
        return true;
    };
    let stored = if window.get_qp_custom() {
        None
    } else {
        let id = window.get_qp_selected_id().to_string();
        commands::list_quality_presets(store)
            .ok()
            .and_then(|list| list.into_iter().find(|p| p.id == id))
    };
    pixeltorrent::quality_presets::form_changed(
        window.get_qp_name().as_str(),
        &profile,
        stored.as_ref(),
        staged,
    )
}

/// Linked show ids for a preset, sorted, joined for the confirmation state.
/// Open a blank rule draft without writing it to rules.json.
fn load_new_dl_editor(window: &Main, store: &Store) -> Result<(), String> {
    let feeds = store.load_feeds().map_err(|e| e.to_string())?;
    window.set_dl_note("".into());
    window.set_dl_series(false);
    window.set_dl_missing_count(0);
    window.set_dl_failed_count(0);
    window.set_dl_selected_id(DL_NEW_RULE_ID.into());
    window.set_dl_name("New rule".into());
    window.set_dl_show("".into());
    window.set_dl_episodes("".into());
    window.set_dl_must("".into());
    window.set_dl_must_not("".into());
    window.set_dl_dir("".into());
    window.set_dl_min_quality("Any".into());
    window.set_dl_resolution("Any".into());
    window.set_dl_source("Any".into());
    window.set_dl_video("Any".into());
    window.set_dl_audio("Any".into());
    window.set_dl_version("Any".into());
    window.set_dl_group("".into());
    window.set_dl_preset_id("".into());
    window.set_dl_preset_name("".into());
    window.set_dl_preset_pending("".into());
    window.set_dl_preset_ask(false);
    window.set_dl_base_profile("".into());
    window.set_dl_use_regex(false);
    window.set_dl_ignore_days("0".into());
    window.set_dl_layout("default".into());
    window.set_dl_error("".into());
    let feed_rows: Vec<DlFeedRow> = feeds
        .iter()
        .map(|f| DlFeedRow {
            id: f.id.clone().into(),
            name: feed_display_title(f).into(),
            checked: true,
        })
        .collect();
    window.set_dl_feeds(ModelRc::new(Rc::new(VecModel::from(feed_rows))));
    rebuild_dl_facets_with(window, store, Some(&[]))?;
    refresh_dl_preview(window, store)
}

/// Rule list model; drops a selection that no longer exists.
fn refresh_dl_rules(window: &Main, store: &Store) -> Result<(), String> {
    let rules = commands::list_rules(store).map_err(|e| e.message)?;
    let selected = window.get_dl_selected_id().to_string();
    let series = store.load_series().map_err(|e| e.to_string())?;
    let series_ids: Vec<String> = series
        .iter()
        .map(|s| format!("{DL_SERIES_PREFIX}{}", s.id))
        .collect();
    if !selected.is_empty()
        && selected != DL_NEW_RULE_ID
        && !rules.iter().any(|r| r.id == selected)
        && !series_ids.contains(&selected)
    {
        window.set_dl_selected_id("".into());
    }
    let mut rows: Vec<DlRuleRow> = rules
        .iter()
        .map(|r| DlRuleRow {
            id: r.id.clone().into(),
            name: r.name.clone().into(),
            enabled: r.enabled,
            kind: "rule".into(),
        })
        .collect();
    if !series.is_empty() {
        rows.push(DlRuleRow {
            id: "".into(),
            name: "FOLLOWED SHOWS".into(),
            enabled: false,
            kind: "header".into(),
        });
    }
    rows.extend(series.iter().map(|s| DlRuleRow {
        id: format!("{DL_SERIES_PREFIX}{}", s.id).into(),
        name: s.title.clone().into(),
        enabled: s.monitored,
        kind: "series".into(),
    }));
    window.set_dl_rules(ModelRc::new(Rc::new(VecModel::from(rows))));
    let _ = refresh_quality_presets(window, store);
    Ok(())
}

/// Persist the editor as the selected rule (or a new one when none is).
fn save_dl_editor(window: &Main, store: &Store) -> Result<String, commands::CmdError> {
    let all_ids: Vec<String> = window
        .get_dl_feeds()
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    let checked = checked_dl_feed_ids(window);
    let feed_ids = commands::rule_feed_scope(&all_ids, &checked)?;
    let input = commands::RuleInput {
        name: window.get_dl_name().to_string(),
        show: window.get_dl_show().to_string(),
        episodes: window.get_dl_episodes().to_string(),
        must: window.get_dl_must().to_string(),
        must_not: window.get_dl_must_not().to_string(),
        rule_dir: window.get_dl_dir().to_string(),
        min_quality: clearing_any(window.get_dl_min_quality().as_str()),
        resolution: clearing_any(window.get_dl_resolution().as_str()),
        source: clearing_any(window.get_dl_source().as_str()),
        video_codec: clearing_any(window.get_dl_video().as_str()),
        audio_codec: clearing_any(window.get_dl_audio().as_str()),
        version: clearing_any(window.get_dl_version().as_str()),
        group: window.get_dl_group().to_string(),
        use_regex: window.get_dl_use_regex(),
        ignore_days: window.get_dl_ignore_days().to_string(),
        layout: window.get_dl_layout().to_string(),
        enabled: store
            .load_rules()
            .map(|rs| {
                rs.iter()
                    .find(|r| r.id == window.get_dl_selected_id().as_str())
                    .is_none_or(|r| r.enabled)
            })
            .unwrap_or(true),
        feed_ids,
    };
    let selected = window.get_dl_selected_id().to_string();
    if selected == DL_NEW_RULE_ID {
        commands::add_rule(store, &input)
    } else {
        commands::update_rule(store, &selected, &input).map(|()| selected)
    }
}

/// Simple-mode ticks back into the raw rule fields.
fn apply_simple_facets(window: &Main, store: &Store) {
    let mut facets = SimpleFacets {
        show_query: window.get_dl_show().to_string(),
        ..SimpleFacets::default()
    };
    for row in window.get_dl_facets().iter() {
        if !row.checked {
            continue;
        }
        let value = row.value.to_string();
        match row.category.as_str() {
            "Resolution" => facets.resolutions.push(value),
            "Video" => facets.video_codecs.push(value),
            "Audio" => facets.audio_codecs.push(value),
            "Source" => facets.sources.push(value),
            "Group" => facets.groups.push(value),
            _ => {}
        }
    }
    let mut tmp = DownloadRule::new("preview");
    rules::simple_to_rule(&mut tmp, &facets);
    window.set_dl_resolution(rule_form_value(&tmp.resolution).into());
    window.set_dl_video(rule_form_value(&tmp.video_codec).into());
    window.set_dl_audio(rule_form_value(&tmp.audio_codec).into());
    window.set_dl_source(rule_form_value(&tmp.source).into());
    window.set_dl_group(tmp.group.into());
    if refresh_dl_preview(window, store).is_err() {
        // Preview is best-effort; the saved rule still validates on save.
    }
}

fn reset_feed_form(window: &Main) {
    window.set_feed_form_mode("add".into());
    window.set_feed_form_id("".into());
    window.set_feed_form_error("".into());
    window.set_feed_url("".into());
    window.set_feed_name("".into());
    window.set_follow_quality("".into());
    window.set_follow_folder("".into());
    window.set_follow_own_folder(true);
}

fn refresh(window: &Main, shared: &Arc<Shared>, engine: &Engine<PeerSession>, store: &Store) {
    if shared.is_locked() {
        lock_tray();
        return;
    }
    let jobs = engine.jobs();
    let view = view_snapshot(shared);
    let tags = lock_tags(shared).clone();
    let reduced = store
        .load_settings()
        .map(|s| s.speed_reduced)
        .unwrap_or(false);
    let selection = apply_view(window, shared, &jobs, &view, &tags, reduced);
    sync_details_with(window, shared, engine, &selection);
    let mut problems = Vec::new();
    if let Err(e) = update_feed_panel(window, store) {
        problems.push(format!("feeds unreadable: {e}"));
    }
    automation_ui::refresh(window, shared, store, &jobs);
    if !problems.is_empty() {
        window.set_status(problems.join(" | ").into());
    }
}

fn caps_text(settings: &Settings) -> String {
    let mode = if settings.speed_reduced {
        "Reduced"
    } else {
        "Normal"
    };
    format!(
        "{mode} · per-torrent {} · total {} · max active {}",
        settings.per_torrent_cap, settings.total_cap, settings.max_active
    )
}

fn push_caps_to_ui(window: &Main, settings: &Settings) {
    window.set_speed_reduced(settings.speed_reduced);
    window.set_caps_text(caps_text(settings).into());
}

/// Push stored Settings into the form fields. Called at startup and after
/// a successful save, never from periodic refresh, so unsaved edits stay.
fn push_settings_to_ui(window: &Main, settings: &Settings) {
    window.set_save_path(settings.save_path.clone().into());
    window.set_poll_secs(settings.poll_secs.to_string().into());
    window.set_down_cap(settings.down_cap_kbps.to_string().into());
    window.set_up_cap(settings.up_cap_kbps.to_string().into());
    window.set_alt_down_cap(settings.alt_down_cap_kbps.to_string().into());
    window.set_alt_up_cap(settings.alt_up_cap_kbps.to_string().into());
    window.set_per_torrent_cap(settings.per_torrent_cap.to_string().into());
    window.set_total_cap(settings.total_cap.to_string().into());
    window.set_max_active(settings.max_active.to_string().into());
    window.set_share_ratio(settings.share_ratio.to_string().into());
    window.set_seed_time(settings.seed_time_mins.to_string().into());
    window.set_seed_remove(settings.seed_remove);
    window.set_listen_enabled(settings.enable_incoming);
    window.set_listen_port(settings.listen_port.to_string().into());
    window.set_upnp_enabled(settings.upnp);
    window.set_ipv4_only(settings.ipv4_only);
    window.set_utp_enabled(settings.utp_enabled);
    window.set_dht_enabled(settings.dht_enabled);
    window.set_lsd_enabled(settings.lsd_enabled);
    window.set_disable_trackers(settings.disable_trackers);
    window.set_tracker_interval(settings.tracker_interval_secs.to_string().into());
    window.set_blocklist_url(settings.blocklist_url.clone().into());
    window.set_start_paused(settings.start_paused);
    window.set_tracker_url(settings.tracker_list_url.clone().into());
    window.set_content_layout_default(settings.ui.layout().as_key().into());
    window.set_natpmp_enabled(settings.natpmp_enabled);
    window.set_proxy_url(settings.proxy_url.clone().into());
    window.set_proxy_all(settings.proxy_all);
    window.set_vpn_only(settings.vpn_only);
    window.set_vpn_pause_feeds(settings.vpn_pause_feeds);
    let choices = vpn::adapter_choices(&settings.vpn_adapter, &vpn::list_adapters());
    let selected = vpn::choice_index(&settings.vpn_adapter, &choices).unwrap_or(0);
    let (labels, values): (Vec<SharedString>, Vec<SharedString>) = choices
        .into_iter()
        .map(|(label, value)| (label.into(), value.into()))
        .unzip();
    window.set_vpn_adapter_labels(ModelRc::new(Rc::new(VecModel::from(labels))));
    window.set_vpn_adapter_values(ModelRc::new(Rc::new(VecModel::from(values))));
    window.set_vpn_adapter_index(selected as i32);
    window.set_blocklist_enabled(settings.blocklist_enabled);
    window.set_blocklist_path(settings.blocklist_path.clone().into());
    window.set_geoip_enabled(settings.geoip_enabled);
    window.set_geoip_db_path(settings.geoip_db_path.clone().into());
    let q = &settings.quiet;
    window.set_q_notify_complete(q.notify_complete);
    window.set_q_notify_errors(q.notify_errors);
    window.set_q_to_tray(q.minimize_to_tray);
    window.set_q_autostart(q.start_with_windows);
    window.set_q_disk_guard(q.disk_guard);
    window.set_q_disk_min_mb(q.disk_min_mb.to_string().into());
    window.set_q_warn_suspicious(q.warn_suspicious);
    window.set_q_update_check(q.update_check);
    window.set_q_blocklist_auto(q.blocklist_auto_update);
    window.set_q_blocklist_days(q.blocklist_update_days.to_string().into());
    push_caps_to_ui(window, settings);
}

/// Open the shared removal dialog for `ids`; names come from the engine snapshot.
fn request_remove(window: &Main, shared: &Arc<Shared>, ids: Vec<String>, delete_files: bool) {
    let (chosen, names) = commands::removal_choice(&lock_engine(shared), &ids);
    if chosen.is_empty() {
        return;
    }
    *lock_pending_remove(shared) = chosen;
    window.set_remove_title(commands::remove_title(&names).into());
    let names: Vec<SharedString> = names.iter().map(SharedString::from).collect();
    window.set_remove_names(ModelRc::new(Rc::new(VecModel::from(names))));
    window.set_remove_files(delete_files);
    window.set_remove_focus_pending(true);
    window.set_remove_open(true);
}

fn confirm_remove(window: &Main, shared: &Arc<Shared>) {
    let chosen = std::mem::take(&mut *lock_pending_remove(shared));
    let delete_files = window.get_remove_files();
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    // Note history locations, then remove (or keep) in one lib call: a
    // history save failure keeps every job; unreadable history removes
    // with a warning.
    let pending = match commands::remove_chosen_begin(&mut engine, &store, &chosen, delete_files) {
        Ok(pending) => pending,
        Err(e) => {
            report_cmd_error(window, "cannot save episode history", &e);
            window.set_remove_open(false);
            window.set_remove_focus_pending(false);
            refresh(window, shared, &engine, &store);
            return;
        }
    };
    // Removed torrents no longer keep a speed group or queued choice.
    automation_ui::queue_removed(shared, &mut engine);
    if let Ok(tags) = store.load_tags() {
        *lock_tags(shared) = tags;
    }
    window.set_remove_open(false);
    window.set_remove_focus_pending(false);
    refresh(window, shared, &engine, &store);
    drop(engine);
    drop(store);
    automation_ui::apply_pending_groups(shared, Some(window));
    if !pending.deletes_files() {
        let report = pending.finish();
        lock_held(shared).hold_removal(report);
        return show_held(window, shared);
    }
    let main = window.as_weak();
    let shared = shared.clone();
    let removing = shared.removing.clone();
    std::thread::spawn(move || {
        let report = pending.finish();
        lock_held(&shared).hold_removal(report);
        drop(removing);
        let _ = main.upgrade_in_event_loop(move |w| show_held(&w, &shared));
    });
}

fn cancel_remove(window: &Main, shared: &Arc<Shared>) {
    lock_pending_remove(shared).clear();
    window.set_remove_open(false);
    window.set_remove_focus_pending(false);
}

/// Ids visible under a clicked status row with the current text and tag filters.
fn status_visible_ids(shared: &Arc<Shared>, key: &str) -> Vec<String> {
    let (filter, tag) = {
        let view = lock_view(shared);
        (view.filter.clone(), view.tag.clone())
    };
    let tags = lock_tags(shared).clone();
    let jobs = lock_engine(shared).jobs();
    commands::visible_job_ids(&jobs, &filter, StatusFilter::from_key(key), &tags, &tag)
}

fn prepare_status_menu(window: &Main, shared: &Arc<Shared>, key: &str) {
    let key = StatusFilter::from_key(key).as_key().to_owned();
    let ids = status_visible_ids(shared, &key);
    let counts = {
        let jobs = lock_engine(shared).jobs();
        commands::bulk_status_counts(&jobs, &ids)
    };
    window.set_status_menu_key(key.into());
    window.set_status_start_label(format!("Start ({})", counts.startable).into());
    window.set_status_stop_label(format!("Stop ({})", counts.stoppable).into());
    window.set_status_remove_label(format!("Remove ({})…", counts.total).into());
    window.set_status_start_enabled(counts.startable > 0);
    window.set_status_stop_enabled(counts.stoppable > 0);
    window.set_status_remove_enabled(counts.total > 0);
}

/// Start (resume) or stop (pause) every visible torrent under `key` whose state
/// matches the action.
fn run_status_bulk(window: &Main, shared: &Arc<Shared>, key: &str, start: bool) {
    let visible = status_visible_ids(shared, key);
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    let jobs = engine.jobs();
    let ids: Vec<String> = jobs
        .iter()
        .filter(|j| {
            visible.iter().any(|id| id == &j.id) && if start { j.can_start() } else { j.can_stop() }
        })
        .map(|j| j.id.clone())
        .collect();
    let outcome = if start {
        commands::resume_jobs(&mut engine, &ids)
    } else {
        commands::pause_jobs(&mut engine, &ids)
    };
    refresh(window, shared, &engine, &store);
    if let Some(first) = outcome.errors.first() {
        report_cmd_error(window, "bulk action failed", first);
    } else if outcome.changed > 0 {
        window.set_status("".into());
    }
}

fn apply_magnet(
    engine: &mut Engine<PeerSession>,
    link: &str,
    save_dir: &str,
    layout: ContentLayout,
    paused: bool,
) -> Result<String, String> {
    let id = remember_magnet(engine, link)?;
    commands::add_magnet_with(
        engine,
        link,
        save_dir,
        AddOptions {
            layout,
            paused,
            ..Default::default()
        },
    )
    .map(|_| id)
    .map_err(|e| e.message)
}

fn apply_torrent_bytes(
    engine: &mut Engine<PeerSession>,
    bytes: &[u8],
    save_dir: &str,
    layout: ContentLayout,
    paused: bool,
) -> Result<String, String> {
    let id = librqbit::torrent_from_bytes(bytes)
        .map(|m| m.info_hash.as_string())
        .map_err(|e| e.to_string())?;
    engine.backend().remember_source(
        &id,
        Source::TorrentBytes {
            bytes: bytes.to_vec(),
        },
    );
    commands::commit_torrent_bytes_with(
        engine,
        bytes,
        save_dir,
        AddOptions {
            layout,
            paused,
            ..Default::default()
        },
    )
    .map(|_| id)
    .map_err(|e| e.message)
}

/// The scanned qBittorrent folder and its preview rows, waiting for "Import".
type QbScan = Rc<RefCell<Option<(String, Vec<QbPreviewRow>)>>>;

fn clear_qb_scan(window: &Main, scan: &QbScan) {
    *scan.borrow_mut() = None;
    window.set_qb_counts(ModelRc::default());
    window.set_qb_ready(0);
    window.set_qb_incomplete(0);
    window.set_qb_include_incomplete(false);
}

fn scan_qb_dir(window: &Main, shared: &Arc<Shared>, scan: &QbScan, dir: String) {
    clear_qb_scan(window, scan);
    // The scan reads every .torrent in the folder, so it runs without the locks.
    let store = lock_store(shared).clone();
    let rows = commands::qb_scan(&store, &dir).map(|entries| {
        let engine = lock_engine(shared);
        commands::qb_preview_rows(&engine, entries)
    });
    let rows = match rows {
        Ok(rows) => rows,
        Err(e) => {
            window.set_qb_message(e.message.into());
            return;
        }
    };
    if rows.is_empty() {
        window.set_qb_message(format!("No torrents found in {dir}").into());
        return;
    }
    let counts = commands::qb_counts(&rows);
    let lines = [
        ("Torrents found", counts.found),
        ("Ready to import", counts.ready),
        ("Missing some files", counts.incomplete),
        ("Already in PixelTorrent", counts.already),
        ("Could not be read", counts.unreadable),
    ]
    .into_iter()
    .map(|(label, value)| FeedDetailRow {
        label: label.into(),
        value: value.to_string().into(),
    })
    .collect::<Vec<_>>();
    window.set_qb_message(format!("Found in {dir}").into());
    window.set_qb_counts(ModelRc::new(Rc::new(VecModel::from(lines))));
    window.set_qb_ready(counts.ready as i32);
    window.set_qb_incomplete(counts.incomplete as i32);
    *scan.borrow_mut() = Some((dir, rows));
}

fn wire_qb_import(window: &Main, shared: &Arc<Shared>) {
    let scan = QbScan::default();
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let scan = scan.clone();
        window.on_qb_find(move || {
            let Some(w) = weak.upgrade() else { return };
            match platform::qb_dir() {
                Some(dir) => scan_qb_dir(&w, &shared, &scan, dir),
                None => {
                    clear_qb_scan(&w, &scan);
                    w.set_qb_message(
                        "No qBittorrent torrents found on this computer. Use Choose a folder…"
                            .into(),
                    );
                }
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let scan = scan.clone();
        window.on_qb_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            scan_qb_dir(&w, &shared, &scan, dir.to_string_lossy().into_owned());
        });
    }
    {
        let weak = window.as_weak();
        let scan = scan.clone();
        window.on_qb_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            clear_qb_scan(&w, &scan);
            w.set_qb_message("".into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qb_run(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some((dir, rows)) = scan.borrow().clone() else {
                return;
            };
            let include_incomplete = w.get_qb_include_incomplete();
            let selected = commands::qb_selection(&rows, include_incomplete);
            // Re-scan outside the locks; only the adds need the engine and store.
            let store = lock_store(&shared).clone();
            let result = commands::qb_scan(&store, &dir).map(|entries| {
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let done = commands::qb_add_entries(
                    &mut engine,
                    entries,
                    Some(&selected),
                    include_incomplete,
                );
                refresh(&w, &shared, &engine, &store);
                done
            });
            clear_qb_scan(&w, &scan);
            let message = match result {
                Ok(done) => {
                    let mut text = format!("Imported {} torrents.", done.added);
                    if !done.problems.is_empty() {
                        text.push_str(&format!(" Problems: {}", done.problems.join("; ")));
                    }
                    text
                }
                Err(e) => e.message,
            };
            w.set_qb_message(message.into());
        });
    }
}

/// Open the Add window for a .torrent file dropped on the main window.
fn accept_dropped_torrents(window: &Main, shared: &Arc<Shared>) {
    let weak = window.as_weak();
    let shared = shared.clone();
    window.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::Focused(focused) = event {
            shared.focused.store(*focused, Ordering::SeqCst);
            shared.focus_changed_ms.store(now_ms(), Ordering::SeqCst);
        }
        #[cfg(windows)]
        if tells_minimized(event) {
            let weak = weak.clone();
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                lock_window(&w, &shared);
                if shared.is_locked() && is_minimized(&w) {
                    hide_minimized_frame(&w);
                }
            });
        }
        if let WindowEvent::DroppedFile(path) = event {
            let path = path.clone();
            let weak = weak.clone();
            let shared = shared.clone();
            // Windows cannot be created from inside a window event.
            let _ = slint::invoke_from_event_loop(move || {
                let Some(w) = weak.upgrade() else { return };
                if shared.is_locked() {
                    return;
                }
                let Some(file) = commands::dropped_torrent(&path) else {
                    w.set_status("Only .torrent files can be dropped here".into());
                    return;
                };
                offer_add(&shared, PendingSource::File(file), None);
            });
        }
        EventResult::Propagate
    });
}

/// A zero-sized resize is how Windows reports minimizing, whatever caused it.
#[cfg(windows)]
fn tells_minimized(event: &WindowEvent) -> bool {
    matches!(event, WindowEvent::Resized(size) if size.width == 0 || size.height == 0)
}

#[cfg(windows)]
fn hide_minimized_frame(window: &Main) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window.window().with_winit_window(|w| {
        if let Ok(RawWindowHandle::Win32(handle)) = w.window_handle().map(|h| h.as_raw()) {
            platform::hide_minimized_frame(handle.hwnd.get() as _);
        }
    });
}

/// Lock when the window is minimized. X11 sends no event for it, so ask.
#[cfg(unix)]
fn watch_minimized(window: &Main, shared: &Arc<Shared>) -> slint::Timer {
    let weak = window.as_weak();
    let shared = shared.clone();
    let timer = slint::Timer::default();
    let every = Duration::from_millis(500);
    timer.start(slint::TimerMode::Repeated, every, move || {
        let Some(w) = weak.upgrade() else { return };
        if !w.window().is_visible() {
            return;
        }
        let minimized = minimized_on_desktop(&w);
        w.set_minimize_reported(minimized.is_some());
        if minimized == Some(true) {
            lock_window(&w, &shared);
        }
    });
    timer
}

/// Save engine and stats state; shared by every way of leaving the app.
fn shutdown_save(shared: &Arc<Shared>) {
    let step = Instant::now();
    save_stats_if_dirty(shared);
    log_close_step("saving statistics", step);
    let step = Instant::now();
    let mut engine = lock_engine(shared);
    log_close_step("waiting for the torrent list", step);
    let step = Instant::now();
    if let Err(e) = engine.save_all() {
        log::error!("save on close failed: {e}");
    } else {
        log::info!("state saved on close");
    }
    let count = engine.torrent_count();
    drop(engine);
    log_close_step(&format!("saving {count} torrents"), step);
    let step = Instant::now();
    automation_ui::save_groups_on_exit(shared);
    log_close_step("saving speed groups", step);
}

/// So that a slow close shows in the log which part of it was slow.
fn log_close_step(step: &str, since: Instant) {
    log::info!("closing: {step} took {} ms", since.elapsed().as_millis());
}

/// When the user asked to quit, for the total at the end of `main`.
static CLOSING_SINCE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Gone from the screen at once, however long the saving then takes.
fn hide_windows(shared: &Arc<Shared>) {
    if let Some(w) = lock_add_window(shared).clone().and_then(|w| w.upgrade()) {
        let _ = w.hide();
    }
    if let Some(w) = lock_files_window(shared).clone().and_then(|w| w.upgrade()) {
        let _ = w.hide();
    }
    if let Some(w) = lock_main(shared).clone().and_then(|w| w.upgrade()) {
        let _ = w.hide();
    }
}

/// The system will not wait for the window to be closed: save now.
#[cfg(windows)]
fn save_for_session_end(shared: &Arc<Shared>) {
    log::info!("Windows is ending the session: saving");
    let _ = save_waiting(shared);
    shutdown_save(shared);
}

/// Ending the process from outside (sign out, shutdown, Ctrl+C) quits as the
/// menu does. A second signal ends it at once.
#[cfg(unix)]
fn quit_on_signals(shared: &Arc<Shared>) {
    use tokio::signal::unix::{signal, SignalKind};
    let shared = shared.clone();
    std::thread::spawn(move || {
        let watch = async {
            let mut term = signal(SignalKind::terminate())?;
            let mut interrupt = signal(SignalKind::interrupt())?;
            tokio::select! { _ = term.recv() => {}, _ = interrupt.recv() => {} }
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || quit_app(&shared));
            tokio::select! {
                _ = term.recv() => std::process::exit(130),
                _ = interrupt.recv() => std::process::exit(130),
            }
            #[allow(unreachable_code)]
            {
                std::io::Result::Ok(())
            }
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        if let Err(e) = runtime.and_then(|rt| rt.block_on(watch)) {
            log::warn!("cannot watch for signals to quit: {e}");
        }
    });
}

/// A link opened from now on would be lost with the window.
fn stop_answering(shared: &Arc<Shared>) {
    let guard = shared.instance.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(guard) = guard.as_ref() {
        guard.close();
    }
}

/// Links that were accepted, but whose turn on the UI thread will not come.
fn keep_launched(shared: &Arc<Shared>) {
    let items = std::mem::take(&mut *lock_launched(shared));
    let choices = take_choices(shared);
    let refused = lock_add(shared).keep(items, choices);
    if refused == 0 {
        return;
    }
    let text = add_flow::refused_text(refused);
    log::error!("{text}");
    let noted = lock_store(shared).save_note(&text);
    if let Err(e) = noted {
        log::error!("cannot keep that message for the next start: {e}");
    }
}

/// Leave for real: save, remove the tray icon, stop the event loop.
fn quit_app(shared: &Arc<Shared>) {
    let since = *CLOSING_SINCE.get_or_init(Instant::now);
    log::info!("closing: started");
    stop_answering(shared);
    hide_windows(shared);
    log_close_step("hiding the window", since);
    keep_launched(shared);
    let links = save_waiting(shared);
    shutdown_save(shared);
    if let Err(problem) = links {
        if !platform::shutting_down() {
            error_box(
                "PixelTorrent is closing",
                &format!("PixelTorrent {problem}"),
            );
        }
    }
    // Dropping the tray removes its icon before the process ends.
    #[cfg(windows)]
    let tray = shared.tray.lock().unwrap_or_else(|e| e.into_inner()).take();
    #[cfg(windows)]
    drop(tray);
    log_close_step("everything before the event loop ends", since);
    let _ = slint::quit_event_loop();
}

/// Quit like the Quit menu does, then start again as the window was.
fn restart_app(shared: &Arc<Shared>) {
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let minimized = main.is_some_and(|w| !on_screen(&w));
    shared.restart_minimized.store(minimized, Ordering::SeqCst);
    shared.restart.store(true, Ordering::SeqCst);
    quit_app(shared);
}

/// Status line and, when wanted, a notification about the VPN.
fn vpn_notice(shared: &Arc<Shared>, text: &str) {
    log::warn!("vpn: {text}");
    post_status(shared, text.to_owned());
    let wanted = lock_store(shared)
        .load_settings()
        .is_ok_and(|s| s.quiet.notify_errors);
    if wanted {
        tray_notify(shared, "PixelTorrent", text, false);
    }
}

/// Runs on the monitor thread.
fn handle_vpn_events(shared: &Arc<Shared>, events: &[VpnEvent]) {
    for event in events {
        let action = vpn::apply_event(&mut lock_engine(shared), event);
        match action {
            // The worker restarts when nothing is being moved or deleted.
            vpn::Action::Restart => shared.vpn_restart.request(),
            _ => vpn_notice(shared, action.message()),
        }
        if action == vpn::Action::Resumed {
            if let Some(tx) = shared
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                let _ = tx.send(WorkerRequest::PollFeeds(None));
            }
        }
    }
}

/// The restart the monitor asked for, once no files are on the move.
fn restart_for_vpn_when_idle(shared: &Arc<Shared>) {
    if !shared.vpn_restart.is_pending() || Arc::strong_count(&shared.removing) > 1 {
        return;
    }
    {
        let engine = lock_engine(shared);
        if engine.jobs().iter().any(|j| engine.is_moving(&j.id)) {
            return;
        }
    }
    let step = shared
        .vpn_restart
        .step(&lock_store(shared), rss::now_unix());
    match step {
        vpn::RestartStep::Wait => {}
        vpn::RestartStep::Restart => {
            vpn_notice(shared, vpn::Action::Restart.message());
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || restart_app(&shared));
        }
        vpn::RestartStep::TellUser => {
            vpn_notice(
                shared,
                "VPN is back. Restart PixelTorrent to carry on downloading.",
            );
            let main = lock_main(shared).clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(w) = main.and_then(|w| w.upgrade()) {
                    w.set_vpn_restart_needed(true);
                }
            });
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Bring the main window back from the tray or the taskbar. It can come back
/// locked: ask again before showing anything more.
fn show_main_window(shared: &Arc<Shared>) {
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    if let Some(w) = main {
        if !on_screen(&w) {
            lock_window(&w, shared);
        }
        w.window().set_minimized(false);
        let _ = w.show();
    }
}

/// Hide to the tray: with the app lock on, a hidden window is a locked one.
fn hide_main_window(window: &Main, shared: &Arc<Shared>) {
    lock_window(window, shared);
    let _ = window.hide();
}

/// With the app lock on, hide everything behind the lock screen and clear what
/// was showing.
fn lock_window(window: &Main, shared: &Arc<Shared>) {
    if !shared.gate.lock() {
        return;
    }
    clear_details(window);
    *lock_selected(shared) = Selection::default();
    lock_pending_remove(shared).clear();
    let choices = take_choices(shared);
    *lock_files(shared) = None;
    lock_add(shared).put_back(choices);
    let _ = save_waiting(shared);
    hide_add_window(shared);
    hide_files_window(shared);
    // An episode history still loading must not open over the lock screen.
    lock_dialog_guard(shared).closed();
    if window.get_qp_open() && qp_dirty(window, &lock_store(shared)) {
        lock_held(shared).hold("Unsaved quality preset changes were dropped when the app locked.");
    }
    window.set_jobs(ModelRc::new(Rc::new(VecModel::from(Vec::<JobRow>::new()))));
    window.set_summary_text("".into());
    window.set_count_all(0);
    window.set_count_downloading(0);
    window.set_count_paused(0);
    window.set_count_seeding(0);
    window.set_count_finished(0);
    window.set_count_attention(0);
    lock_held(shared).hold_again(&window.get_status());
    window.set_status("".into());
    window.set_unlock_pin("".into());
    for clear in [
        Main::set_lock_current,
        Main::set_lock_new,
        Main::set_lock_confirm,
        Main::set_lock_message,
    ] {
        clear(window, "".into());
    }
    calendar_ui::clear(window, shared);
    window.set_locked(true);
    lock_tray();
}

/// Leave the lock screen and bring the normal view and held launch items back.
fn unlock_window(window: &Main, shared: &Arc<Shared>) {
    let unlocked = shared.gate.unlock(on_screen(window));
    shared.lock_failures.store(0, Ordering::SeqCst);
    window.set_unlock_pin("".into());
    window.set_unlock_busy(false);
    window.set_lock_message("".into());
    if !unlocked {
        return;
    }
    window.set_locked(false);
    // Written while locked, so nobody saw it.
    lock_held(shared).hold(window.get_status());
    window.set_status("".into());
    calendar_ui::refresh(shared);
    refresh_main(shared);
    open_next_add(shared);
    show_held(window, shared);
}

/// Tray icon click: hide only when the window is visible, restored and in
/// front (allowing for focus moving to the taskbar just before the click).
fn toggle_main_window(shared: &Arc<Shared>) {
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    let focused = shared.focused.load(Ordering::SeqCst);
    let changed = shared.focus_changed_ms.load(Ordering::SeqCst);
    let lost_recently = !focused && changed > 0 && now_ms().saturating_sub(changed) < 300;
    let in_front = focused || lost_recently;
    if on_screen(&w) && in_front {
        hide_main_window(&w, shared);
    } else {
        show_main_window(shared);
    }
}

/// Change the app lock off the UI thread: hashing the PIN takes a while.
fn change_lock(
    window: &Main,
    shared: &Arc<Shared>,
    enabled: bool,
    done: &'static str,
    change: impl FnOnce(&Store) -> Result<(), CmdError> + Send + 'static,
) {
    if shared.unlock_busy.swap(true, Ordering::SeqCst) {
        return;
    }
    window.set_unlock_busy(true);
    window.set_lock_message("Checking…".into());
    let store = lock_store(shared).clone();
    let weak = window.as_weak();
    let shared = shared.clone();
    std::thread::spawn(move || {
        let result = change(&store);
        let _ = slint::invoke_from_event_loop(move || {
            shared.unlock_busy.store(false, Ordering::SeqCst);
            let Some(w) = weak.upgrade() else { return };
            w.set_unlock_busy(false);
            if let Err(e) = result {
                w.set_lock_message(e.message.into());
                return;
            }
            shared.gate.set_enabled(enabled);
            w.set_lock_enabled(enabled);
            w.set_lock_damaged(false);
            w.set_lock_current("".into());
            w.set_lock_new("".into());
            w.set_lock_confirm("".into());
            w.set_lock_message(done.into());
            // The window may have been hidden or minimized while the PIN was hashed.
            if !enabled && shared.is_locked() {
                unlock_window(&w, &shared);
            } else if !on_screen(&w) {
                lock_window(&w, &shared);
            }
        });
    });
}

/// Pick a .torrent file and open the Add window (no locks held across the dialog).
fn pick_and_open_add_file(shared: &Arc<Shared>) {
    if shared.is_locked() {
        show_main_window(shared);
        return;
    }
    let picked = rfd::FileDialog::new()
        .add_filter("Torrent", &["torrent"])
        .pick_file();
    let Some(path) = picked else { return };
    let path = path.to_string_lossy().into_owned();
    offer_add(shared, PendingSource::File(path), None);
}

/// Show the torrents tab and focus the magnet-link box.
fn focus_add_link(shared: &Arc<Shared>) {
    show_main_window(shared);
    if shared.is_locked() {
        return;
    }
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    w.set_active_tab(0);
    let weak = w.as_weak();
    // Let the torrents tab exist before asking its input to take focus.
    slint::Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(w) = weak.upgrade() {
            w.set_add_focus_request(1);
        }
    });
}

fn toggle_pause_all_from_tray(shared: &Arc<Shared>) {
    if shared.is_locked() {
        return;
    }
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    let mut engine = lock_engine(shared);
    let store = lock_store(shared);
    match commands::toggle_pause_all(&mut engine) {
        Ok(()) => {
            w.set_status("".into());
            refresh(&w, shared, &engine, &store);
        }
        Err(e) => report_cmd_error(&w, "tray pause/resume failed", &e),
    }
}

#[cfg(unix)]
fn tray_notify(shared: &Arc<Shared>, title: &str, body: &str, warning: bool) {
    if shared.is_locked() {
        platform::notify(applock::NOTICE_TITLE, applock::NOTICE_BODY, false);
        return;
    }
    platform::notify(title, body, warning);
}

#[cfg(windows)]
fn tray_notify(shared: &Arc<Shared>, title: &str, body: &str, warning: bool) {
    let (title, body, warning) = if shared.is_locked() {
        (applock::NOTICE_TITLE, applock::NOTICE_BODY, false)
    } else {
        (title, body, warning)
    };
    if let Some(t) = shared
        .tray
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        t.notify(title, body, warning);
    }
}

/// Put text in the status bar from any thread.
/// Locate (with a folder picker) or Download again, all off the UI thread. No
/// `id`: whichever removed torrent the folder belongs to.
/// The result is a status line; nothing pops up.
fn reattach_job(shared: &Arc<Shared>, id: String, locate: bool) {
    let shared = shared.clone();
    std::thread::spawn(move || {
        let result = if locate {
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            post_progress(&shared, format!("Checking files in {}…", dir.display()));
            let backend = lock_engine(&shared).backend().clone();
            if id.is_empty() {
                reattach::locate_removed(&shared.engine, &backend, &shared.store, &dir)
            } else {
                reattach::locate(&shared.engine, &backend, &shared.store, &id, &dir)
            }
        } else {
            reattach::reattach(&shared.engine, &id, Action::DownloadAgain)
        };
        let status = result.unwrap_or_else(|e| {
            let what = if locate { "Locate" } else { "Download" };
            format!("{what} failed: {}", e.message)
        });
        let main = lock_main(&shared).clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = main.and_then(|m| m.upgrade()) else {
                return;
            };
            {
                let engine = lock_engine(&shared);
                let store = lock_store(&shared);
                if let Ok(tags) = store.load_tags() {
                    *lock_tags(&shared) = tags;
                }
                refresh(&w, &shared, &engine, &store);
            }
            // Locate puts a removed torrent's speed group back in the file.
            automation_ui::reload(&shared);
            if w.get_episode_history_open() {
                let series_id = w.get_episode_history_series_id().to_string();
                spawn_episode_dialog(w.as_weak(), shared.clone(), series_id, false);
            }
            say(&w, &shared, status);
        });
    });
}

/// A result or problem in the status bar, from any thread.
fn post_status(shared: &Arc<Shared>, text: String) {
    let main = lock_main(shared).clone();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = main.and_then(|w| w.upgrade()) {
            say(&w, &shared, text);
        }
    });
}

/// Like `post_status`, for work that still runs: not worth keeping.
fn post_progress(shared: &Arc<Shared>, text: String) {
    let main = lock_main(shared).clone();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let w = main.and_then(|w| w.upgrade());
        if let Some(w) = w.filter(|_| !shared.is_locked()) {
            w.set_status(text.into());
        }
    });
}

/// Put text under the Background section from any thread.
fn post_quiet_message(shared: &Arc<Shared>, text: String) {
    let main = lock_main(shared).clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = main.and_then(|w| w.upgrade()) {
            w.set_q_message(text.into());
        }
    });
}

/// Save a PNG of every screen the UI has (see `screenshot::plan`) under
/// `<data dir>\screenshots\<time>\`, then put the window back as it was.
/// Started by launching the app with `--screenshots`.
fn capture_screens(shared: &Arc<Shared>) {
    show_main_window(shared);
    if shared.is_locked() {
        let msg = applock::SCREENSHOTS_LOCKED_MESSAGE;
        log::warn!("{msg}");
        if let Some(w) = lock_main(shared).clone().and_then(|w| w.upgrade()) {
            w.set_lock_message(msg.into());
        }
        return;
    }
    let main = lock_main(shared).clone().and_then(|w| w.upgrade());
    let Some(w) = main else { return };
    let plan = pixeltorrent::screenshot::plan(include_str!("../ui/main.slint"));
    let dir = data_dir()
        .join("screenshots")
        .join(rss::now_unix().to_string());
    if let Err(e) = std::fs::create_dir_all(&dir) {
        w.set_status(format!("screenshots: cannot create {}: {e}", dir.display()).into());
        return;
    }
    let (tab, detail, view, section, dl_open) = (
        w.get_active_tab(),
        w.get_detail_tab(),
        w.get_feed_view(),
        w.get_settings_section(),
        w.get_dl_open(),
    );
    let selected_before = w.get_selected_id().to_string();
    let mut picked = false;
    let first_job = {
        let engine = lock_engine(shared);
        engine.jobs().into_iter().next().map(|j| j.id)
    };
    let has_torrent = if !selected_before.is_empty() {
        true
    } else if let Some(id) = first_job {
        {
            let engine = lock_engine(shared);
            push_details(&w, shared, &engine, &id);
        }
        let mut sel = lock_selected(shared);
        sel.ids = vec![id.clone()];
        sel.anchor = Some(id.clone());
        sel.detail = Some(id);
        picked = true;
        true
    } else {
        false
    };
    let (plan, skipped_details) = pixeltorrent::screenshot::plan_for(&plan, has_torrent);
    let mut saved = 0;
    let mut failure = None;
    let mut add_screen = None;
    for screen in &plan {
        w.set_active_tab(screen.active_tab);
        if screen.active_tab == 4 {
            // Its usual redraw is asynchronous.
            calendar_ui::build_now(&w, shared);
        }
        if let Some(d) = screen.detail_tab {
            w.set_detail_tab(d);
        }
        if let Some(v) = screen.feed_view {
            w.set_feed_view(v);
            w.invoke_filter_feed_entries(w.get_feed_item_query());
        }
        if let Some(sec) = screen.settings_section {
            // The page must exist before it can scroll: render it once, then
            // let the jump's change handler run.
            let _ = w.window().take_snapshot();
            w.set_settings_jump(sec);
            slint::platform::update_timers_and_animations();
        }
        if screen.downloader {
            w.invoke_open_downloader();
        } else {
            w.set_dl_open(false);
        }
        if screen.add_window {
            // Its own window, taken after the loop: see `capture_add_window`.
            add_screen = Some(screen.file.clone());
            continue;
        }
        save_shot(
            w.window().take_snapshot(),
            &dir,
            &screen.file,
            &mut saved,
            &mut failure,
        );
    }
    w.set_active_tab(tab);
    w.set_detail_tab(detail);
    w.set_feed_view(view);
    w.set_settings_jump(section);
    w.set_dl_open(dl_open);
    w.invoke_filter_feed_entries(w.get_feed_item_query());
    if picked {
        clear_details(&w);
        *lock_selected(shared) = Selection::default();
    }
    match add_screen {
        Some(file) => capture_add_window(shared, &w, dir, file, saved, failure, skipped_details),
        None => finish_screens(&w, &dir, saved, failure, skipped_details),
    }
}

fn save_shot(
    shot: Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>, slint::PlatformError>,
    dir: &std::path::Path,
    file: &str,
    saved: &mut usize,
    failure: &mut Option<String>,
) {
    match shot {
        Ok(buf) => {
            let png =
                pixeltorrent::screenshot::encode_png(buf.width(), buf.height(), buf.as_bytes());
            match std::fs::write(dir.join(format!("{file}.png")), png) {
                Ok(()) => *saved += 1,
                Err(e) => *failure = Some(format!("write failed: {e}")),
            }
        }
        Err(e) => *failure = Some(format!("snapshot failed: {e}")),
    }
}

/// The Add window is a window of its own, so nothing the user is adding is
/// touched. The GPU renderers can only be read back once the event loop has
/// created and drawn a new window, so the picture is taken a moment later.
fn capture_add_window(
    shared: &Arc<Shared>,
    w: &Main,
    dir: std::path::PathBuf,
    file: String,
    mut saved: usize,
    mut failure: Option<String>,
    skipped_details: usize,
) {
    let add = AddWindow::new().expect("add window failed");
    add.set_dark_theme(view_snapshot(shared).prefs.dark_theme);
    add.set_source_summary("Example torrent".into());
    let save_path = lock_store(shared).load_settings().map(|s| s.save_path);
    add.set_save_dir(save_path.unwrap_or_default().into());
    add.set_group_choices(ModelRc::new(VecModel::from(automation_ui::group_choices(
        shared,
    ))));
    let _ = add.show();
    let main = w.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(500), move || {
        save_shot(
            add.window().take_snapshot(),
            &dir,
            &file,
            &mut saved,
            &mut failure,
        );
        let _ = add.hide();
        if let Some(w) = main.upgrade() {
            finish_screens(&w, &dir, saved, failure, skipped_details);
        }
    });
}

/// Name the folder in `latest.txt`, written last so it means "all saved".
fn finish_screens(
    w: &Main,
    dir: &std::path::Path,
    saved: usize,
    failure: Option<String>,
    skipped_details: usize,
) {
    let _ = std::fs::write(
        data_dir().join("screenshots").join("latest.txt"),
        dir.display().to_string(),
    );
    let skipped_note = if skipped_details > 0 {
        format!(" Skipped {skipped_details} detail screenshots: no torrent to select.")
    } else {
        String::new()
    };
    let note = match failure {
        Some(f) => format!("Screenshots: {saved} saved, then {f}{skipped_note}"),
        None => format!(
            "Saved {saved} screenshots to {}{skipped_note}",
            dir.display()
        ),
    };
    log::info!("{note}");
    w.set_status(note.into());
}

/// Open links or files handed to the app on the command line or forwarded
/// from a second launch. Runs on the UI thread. With nothing to open the
/// window is just brought forward.
fn handle_launch_items(shared: &Arc<Shared>) {
    show_main_window(shared);
    let items = std::mem::take(&mut *lock_launched(shared));
    for item in items {
        let source = match item {
            instance::LaunchItem::Magnet(link) => PendingSource::Magnet(link),
            instance::LaunchItem::TorrentFile(path) => match commands::dropped_torrent(&path) {
                Some(file) => PendingSource::File(file),
                None => {
                    post_status(
                        shared,
                        format!("The .torrent file {} could not be found", path.display()),
                    );
                    continue;
                }
            },
        };
        offer_add(shared, source, None);
    }
}

/// Per-worker state for the quiet-background checks.
#[derive(Default)]
struct QuietState {
    notices: quiet::NoticeTracker,
    disk_blocked: bool,
}

static BACKGROUND_BUSY: AtomicBool = AtomicBool::new(false);
static UPDATE_ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// One second of quiet-background work: low-disk hold, completion and
/// failure notices, and (every minute) the slow network chores.
fn quiet_tick(shared: &Arc<Shared>, state: &mut QuietState, tick: u64) {
    let (prefs, save_dir) = {
        let store = lock_store(shared);
        match store.load_settings() {
            Ok(s) => {
                let dir = commands::resolve_save_dir(&s, None);
                let dir = if dir.trim().is_empty() {
                    s.save_path.clone()
                } else {
                    dir
                };
                (s.quiet, dir)
            }
            Err(_) => return,
        }
    };
    shared
        .to_tray
        .store(prefs.minimize_to_tray, Ordering::Relaxed);

    if tick.is_multiple_of(5) {
        let drive = quiet::drive_label(&save_dir);
        let free = quiet::free_bytes(Path::new(&save_dir));
        let reason = quiet::disk_block_reason(free, &prefs, state.disk_blocked, &drive);
        if reason.is_some() != state.disk_blocked {
            state.disk_blocked = reason.is_some();
            lock_engine(shared).set_disk_block(reason.clone());
            match reason {
                Some(msg) => {
                    post_status(shared, msg.clone());
                    tray_notify(shared, "Downloads paused: low disk space", &msg, true);
                }
                None => {
                    post_status(
                        shared,
                        "Enough disk space again: downloads resumed".to_owned(),
                    );
                }
            }
        }
    }

    let jobs = lock_engine(shared).jobs();
    let risky = |id: &str| -> Vec<String> {
        let engine = lock_engine(shared);
        match engine.file_details(id) {
            Ok(files) => quiet::suspicious_among(
                files.iter().filter(|f| f.included).map(|f| f.name.as_str()),
            ),
            Err(_) => Vec::new(),
        }
    };
    for n in state.notices.observe(&jobs, &prefs, &risky) {
        tray_notify(shared, &n.title, &n.body, n.warning);
    }

    if tick % 60 == 7 && shared.http.is_open() && !BACKGROUND_BUSY.swap(true, Ordering::SeqCst) {
        let shared = shared.clone();
        std::thread::spawn(move || {
            background_chores(&shared);
            BACKGROUND_BUSY.store(false, Ordering::SeqCst);
        });
    }
}

/// Edit the saved quiet prefs under the store lock.
fn update_quiet_prefs(shared: &Arc<Shared>, edit: impl FnOnce(&mut quiet::QuietPrefs)) {
    let store = lock_store(shared);
    if let Ok(mut settings) = store.load_settings() {
        edit(&mut settings.quiet);
        let _ = store.save_settings(&settings);
    }
}

/// Fetch the latest release tag. `Ok(Some)` only when it is newer than this
/// build.
fn fetch_newer_release(shared: &Arc<Shared>) -> Result<Option<quiet::ReleaseInfo>, String> {
    let bytes = shared
        .http
        .fetch_bytes_limit(quiet::LATEST_RELEASE_API, 1024 * 1024)?;
    let text = String::from_utf8_lossy(&bytes);
    let release = quiet::parse_release(&text).ok_or("the release answer was not understood")?;
    Ok(quiet::is_newer(env!("CARGO_PKG_VERSION"), &release.tag).then_some(release))
}

/// Network chores with no lock held: refresh the blocklist and look for a
/// newer release when due.
fn background_chores(shared: &Arc<Shared>) {
    let now = rss::now_unix();
    let Ok(settings) = lock_store(shared).load_settings() else {
        return;
    };
    let q = settings.quiet.clone();
    let url = settings.blocklist_url.trim().to_owned();
    let interval = u64::from(q.blocklist_update_days.max(1)) * 86_400;
    if q.blocklist_auto_update
        && settings.blocklist_enabled
        && !url.is_empty()
        && quiet::is_due(q.blocklist_updated_at, now, interval)
    {
        let out = data_dir().join("blocklist.normalized.txt");
        let fetch = |u: &str| shared.http.fetch_bytes_limit(u, 64 * 1024 * 1024);
        match blocklist::prepare(true, "", &url, &out, &fetch) {
            Ok(_) => {
                update_quiet_prefs(shared, |q| q.blocklist_updated_at = now);
                post_status(
                    shared,
                    "Blocklist updated. It takes effect the next time PixelTorrent starts."
                        .to_owned(),
                );
            }
            Err(e) => {
                // Try again in six hours rather than on the next minute.
                let retry = now.saturating_sub(interval).saturating_add(6 * 3600);
                update_quiet_prefs(shared, |q| q.blocklist_updated_at = retry);
                post_status(shared, format!("Blocklist refresh failed: {e}"));
            }
        }
    }
    if q.update_check && quiet::is_due(q.update_checked_at, now, 86_400) {
        update_quiet_prefs(shared, |q| q.update_checked_at = now);
        if let Ok(Some(release)) = fetch_newer_release(shared) {
            if !UPDATE_ANNOUNCED.swap(true, Ordering::SeqCst) {
                let msg = format!("PixelTorrent {} is available: {}", release.tag, release.url);
                post_status(shared, msg.clone());
                tray_notify(shared, "Update available", &msg, false);
            }
        }
    }
}

/// The search box on the Settings screen.
fn wire_settings_search(window: &Main) {
    let weak = window.as_weak();
    window.on_search_settings(move |query| {
        let Some(w) = weak.upgrade() else { return };
        let desktop = settings_search::Desktop {
            tray: w.get_tray_available(),
            registration: w.get_can_register(),
        };
        let hits: Vec<SettingsHit> = settings_search::search(&query, desktop)
            .into_iter()
            .map(|s| SettingsHit {
                key: s.key.into(),
                title: s.title.into(),
                section_name: settings_search::section_name(s.section).into(),
                section: s.section,
            })
            .collect();
        w.set_settings_hits(ModelRc::new(VecModel::from(hits)));
    });
}

/// Callbacks for the Background settings section, backup/restore, update
/// check and the per-torrent limits.
fn wire_quiet(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_quiet(move || {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let input = commands::QuietInput {
                notify_complete: w.get_q_notify_complete(),
                notify_errors: w.get_q_notify_errors(),
                minimize_to_tray: w.get_q_to_tray(),
                start_with_windows: w.get_q_autostart(),
                disk_guard: w.get_q_disk_guard(),
                disk_min_mb: w.get_q_disk_min_mb().to_string(),
                warn_suspicious: w.get_q_warn_suspicious(),
                update_check: w.get_q_update_check(),
                blocklist_auto_update: w.get_q_blocklist_auto(),
                blocklist_update_days: w.get_q_blocklist_days().to_string(),
            };
            let result = {
                let store = lock_store(&shared);
                commands::apply_quiet(&store, &input)
            };
            match result {
                Ok(saved) => {
                    shared
                        .to_tray
                        .store(saved.quiet.minimize_to_tray, Ordering::Relaxed);
                    #[cfg(windows)]
                    sync_notice_identity(&data_dir(), &saved);
                    let mut message = "Saved.".to_owned();
                    match std::env::current_exe() {
                        Ok(exe) => {
                            if let Err(e) =
                                desktop::set_autostart(saved.quiet.start_with_windows, &exe)
                            {
                                message = format!("Saved, but login startup failed: {e}");
                            }
                        }
                        Err(e) => message = format!("Saved, but the program path is unknown: {e}"),
                    }
                    w.set_q_message(message.into());
                    true
                }
                Err(e) => {
                    // The Save button is far from this section, so use the status bar too.
                    report_cmd_error(&w, "command failed", &e);
                    w.set_q_message(e.message.into());
                    false
                }
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let weak = window.as_weak();
        window.on_set_default_handler(move || {
            let Some(w) = weak.upgrade() else { return };
            let message = match std::env::current_exe().and_then(|exe| desktop::register_handlers(&exe)) {
                #[cfg(windows)]
                Ok(()) => {
                    desktop::open_default_apps_settings();
                    "In Windows Default apps, choose PixelTorrent for magnet links and .torrent files.".to_owned()
                }
                #[cfg(unix)]
                Ok(()) => "Registered for magnet links and .torrent files.".to_owned(),
                Err(e) => format!("Could not register: {e}"),
            };
            w.set_q_message(message.into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_use_recommended_blocklist(move || {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                commands::use_recommended_blocklist(&store)
            };
            match result {
                Ok(saved) => {
                    w.set_blocklist_enabled(saved.blocklist_enabled);
                    w.set_blocklist_url(saved.blocklist_url.clone().into());
                    w.set_blocklist_path("".into());
                    w.set_q_blocklist_auto(saved.quiet.blocklist_auto_update);
                    w.set_q_blocklist_days(saved.quiet.blocklist_update_days.to_string().into());
                    w.set_q_message(
                        "Recommended blocklist turned on. It is downloaded when PixelTorrent next starts, then refreshed automatically."
                            .into(),
                    );
                }
                Err(e) => w.set_q_message(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_backup_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let now = rss::now_unix();
            let Some(path) = rfd::FileDialog::new()
                .add_filter("PixelTorrent backup", &["json"])
                .set_file_name(format!("PixelTorrent-backup-{}.json", date_short(now)))
                .save_file()
            else {
                return;
            };
            let made = {
                let store = lock_store(&shared);
                backup::create(&store, now).and_then(|b| backup::to_json(&b))
            };
            let message = match made {
                Ok(json) => match std::fs::write(&path, json) {
                    Ok(()) => format!("Backup saved to {}", path.display()),
                    Err(e) => format!("Could not write the backup: {e}"),
                },
                Err(e) => format!("Could not make the backup: {e}"),
            };
            w.set_q_message(message.into());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_restore_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(path) = rfd::FileDialog::new()
                .add_filter("PixelTorrent backup", &["json"])
                .pick_file()
            else {
                return;
            };
            let parsed = std::fs::read_to_string(&path)
                .map_err(|e| format!("Could not read the file: {e}"))
                .and_then(|text| backup::parse(&text).map_err(|e| e.to_string()));
            let backup_data = match parsed {
                Ok(b) => b,
                Err(e) => {
                    w.set_q_message(e.into());
                    return;
                }
            };
            let history_clause = {
                let store = lock_store(&shared);
                let presets_load = store.quality_presets_load();
                let mut text = backup::restore_history_notice(
                    &backup_data,
                    &store.episode_history_entry(),
                );
                text.push(' ');
                text.push_str(&backup::restore_presets_notice(
                    &backup_data,
                    &presets_load.entry,
                ));
                if let Some(warning) = &presets_load.warning {
                    text.push(' ');
                    text.push_str(warning);
                }
                text
            };
            let sure = rfd::MessageDialog::new()
                .set_title("Restore backup")
                .set_description(format!(
                    "Replace your current settings, feeds, rules and followed shows with the ones in this backup ({} feed(s), {} rule(s), {} followed show(s))? {} Torrents you are downloading are not affected.",
                    backup_data.feeds.len(),
                    backup_data.rules.len(),
                    backup_data.series.len(),
                    history_clause
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if sure != rfd::MessageDialogResult::Yes {
                return;
            }
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match backup::restore(&store, &backup_data) {
                Ok(summary) => {
                    // A restore replaces presets and shows wholesale: any
                    // pending confirm/repair and staged ticks are stale.
                    *lock_qp_pending(&shared) = None;
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    w.set_qp_repair_text("".into());
                    w.set_dl_preset_pending("".into());
                    w.set_dl_preset_ask(false);
                    let _ = refresh_quality_presets(&w, &store);
                    lock_view(&shared).prefs = backup_data.settings.ui.clone();
                    *lock_tags(&shared) = backup_data.tags.clone();
                    shared
                        .to_tray
                        .store(backup_data.settings.quiet.minimize_to_tray, Ordering::Relaxed);
                    #[cfg(windows)]
                    sync_notice_identity(&data_dir(), &backup_data.settings);
                    refresh(&w, &shared, &engine, &store);
                    w.set_q_message(summary.to_string().into());
                }
                Err(e) => w.set_q_message(format!("Restore failed: {e}").into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_check_updates(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_q_message("Checking…".into());
            let shared = shared.clone();
            std::thread::spawn(move || {
                let text = match fetch_newer_release(&shared) {
                    Ok(Some(r)) => format!("PixelTorrent {} is available: {}", r.tag, r.url),
                    Ok(None) => format!(
                        "You are up to date (version {}).",
                        env!("CARGO_PKG_VERSION")
                    ),
                    Err(e) => format!("Could not check for updates: {e}"),
                };
                post_quiet_message(&shared, text);
            });
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_force_start_job(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::force_start_job(&mut engine, id.as_ref()) {
                Ok(()) => {
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_limits(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let limits = engine.torrent_limits(id.as_ref());
            let name = engine
                .jobs()
                .into_iter()
                .find(|j| j.id == id.as_str())
                .map(|j| j.name)
                .unwrap_or_default();
            let blank = |n: u32| if n == 0 { String::new() } else { n.to_string() };
            w.set_limits_name(name.into());
            w.set_limits_down(blank(limits.down_kbps).into());
            w.set_limits_up(blank(limits.up_kbps).into());
            w.set_limits_ratio(if limits.ratio > 0.0 {
                limits.ratio.to_string().into()
            } else {
                "".into()
            });
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_limits(move |id, down, up, ratio| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::set_job_limits(&mut engine, id.as_ref(), &down, &up, &ratio) {
                Ok(_) => {
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => w.set_status(e.message.into()),
            }
        });
    }
}

/// Register or remove the Windows toast identity for this data folder.
#[cfg(windows)]
fn sync_notice_identity(dir: &Path, settings: &Settings) {
    let app_id = desktop::active_app_id();
    let enabled = settings.quiet.notifications_enabled();
    let icon = dir.join("icon.ico");
    if enabled {
        if let Err(e) = std::fs::write(&icon, include_bytes!("../assets/icon.ico")) {
            log::warn!("cannot write notification icon: {e}");
        }
    }
    let icon = icon.exists().then_some(icon.as_path());
    if let Err(e) = desktop::sync_toast_app_id(app_id, enabled, icon) {
        log::warn!("cannot sync notification app id {app_id}: {e}");
    }
}

fn main() {
    let dir = data_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        // The instance token and saved feeds are private to this user.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .and_then(|_| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)))
            .unwrap_or_else(|e| fatal(format!("Cannot prepare {}: {e}", dir.display())));
    }
    let log_path = match logging::init(&dir) {
        Ok(path) => Some(path),
        Err(e) => {
            eprintln!("pixeltorrent: file logging unavailable: {e}");
            None
        }
    };
    log::info!("PixelTorrent {} starting", env!("CARGO_PKG_VERSION"));
    log::info!(
        "data_dir={} log_file={}",
        dir.display(),
        log_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<unavailable>".to_owned())
    );
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fatal(format!("cannot create data dir {}: {e}", dir.display()));
    }
    // One window per user: a second launch (for example Windows opening a
    // magnet link) hands its arguments to the running copy and exits.
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let launch = instance::parse_args(&raw_args);
    let mut _alone = None;
    let instance_listener = match instance::claim(&dir, &raw_args) {
        Ok(instance::Claim::Forwarded) => return,
        Ok(instance::Claim::Primary(l)) => Some(l),
        Ok(instance::Claim::Alone(lock, e)) => {
            log::warn!("startup: later launches cannot reach this copy: {e}");
            _alone = Some(lock);
            None
        }
        Err(e) => fatal(e.to_string()),
    };
    let store = match Store::open(&dir) {
        Ok(s) => {
            log::info!("store opened at {}", dir.display());
            s
        }
        Err(e) => fatal(format!("cannot open store: {e}")),
    };
    let initial_lock = commands::lock_status(&store);
    log::info!(
        "app lock: enabled={} damaged={}",
        initial_lock.enabled,
        initial_lock.damaged
    );
    // First run with downloads already tracked: seed episode history from
    // the tracked episodes so nothing is lost. Failures are shown in the
    // window's startup problems below, not only logged.
    let history_startup_notice: Option<String> = match store.load_series() {
        Ok(series) => {
            match pixeltorrent::history::EpisodeHistory::seed_if_missing(&store, &series) {
                Ok((_seeded, warning)) => warning,
                Err(e) => {
                    log::warn!("startup: cannot seed episode history: {e}");
                    Some(format!("episode download history unavailable: {e}"))
                }
            }
        }
        Err(e) => {
            log::warn!("startup: cannot seed episode history: {e}");
            Some(format!("episode download history unavailable: {e}"))
        }
    };
    let (mut settings, settings_notice) = match store.load_settings_recover() {
        Ok(s) => s,
        Err(e) => fatal(format!("cannot load settings: {e}")),
    };
    #[cfg(windows)]
    {
        desktop::set_active_app_id(desktop::app_id_for_data_dir(&dir));
        sync_notice_identity(&dir, &settings);
        if let Err(e) = desktop::remove_stale_profile_app_ids() {
            log::warn!("cannot remove old test profile notification ids: {e}");
        }
    }
    if let Some(notice) = &settings_notice {
        log::warn!("startup notice: {notice}");
    }
    log::info!(
        "settings loaded: per_torrent_cap={} total_cap={} max_active={} poll_secs={} save_path={} start_paused={} dark_theme={} listen_port={} upnp={} natpmp={} dht={} lsd={} trackers_disabled={} proxy_configured={} proxy_all={} blocklist_enabled={} geoip_enabled={}",
        settings.per_torrent_cap,
        settings.total_cap,
        settings.max_active,
        settings.poll_secs,
        settings.save_path,
        settings.start_paused,
        settings.ui.dark_theme,
        settings.listen_port,
        settings.upnp,
        settings.natpmp_enabled,
        settings.dht_enabled,
        settings.lsd_enabled,
        settings.disable_trackers,
        !settings.proxy_url.trim().is_empty(),
        settings.proxy_all,
        settings.blocklist_enabled,
        settings.geoip_enabled,
    );
    if settings.save_path.trim().is_empty() {
        settings.save_path = dir.join("downloads").to_string_lossy().into_owned();
        log::info!("no save path configured; using {}", settings.save_path);
        if let Err(e) = store.save_settings(&settings) {
            fatal(format!("cannot save settings: {e}"));
        }
    }
    if let Err(e) = std::fs::create_dir_all(&settings.save_path) {
        fatal(format!(
            "cannot create save path {}: {e}",
            settings.save_path
        ));
    }
    let proxy_plan = match net::proxy_plan(&settings.proxy_url, settings.proxy_all) {
        Ok(plan) => plan,
        Err(e) => fatal(format!("invalid proxy settings: {e}")),
    };
    // The VPN kill switch: resolved before anything opens a connection.
    let vpn_gate = Arc::new(AtomicBool::new(true));
    let vpn_resolution = settings
        .vpn_only
        .then(|| vpn::resolve(&settings.vpn_adapter, &vpn::list_adapters()));
    if let Some(res) = &vpn_resolution {
        vpn_gate.store(matches!(res, Resolution::Found(_)), Ordering::SeqCst);
        log::info!("vpn: only downloading over the VPN, found: {res:?}");
    }
    // .torrent files are always held to the VPN; feeds and the rest only with
    // "Pause feed checks too".
    let http_binding = vpn_resolution
        .as_ref()
        .and_then(|res| vpn::http_binding(res, proxy_plan.http_proxy_url()));
    let app_vpn = vpn_resolution
        .as_ref()
        .map(|_| (http_binding.as_ref(), vpn_gate.clone()));
    let AppHttp {
        general: http,
        torrents: torrent_http,
    } = match AppHttp::new(
        proxy_plan.http_proxy_url(),
        app_vpn,
        settings.vpn_pause_feeds,
    ) {
        Ok(clients) => {
            log::info!("http client ready");
            clients
        }
        Err(e) => fatal(format!("cannot start http client: {e}")),
    };
    // AniList is asked under the same rules as feeds.
    let calendar_vpn = (settings.vpn_only && settings.vpn_pause_feeds).then(|| calendar_ui::Vpn {
        binding: http_binding.clone(),
        gate: vpn_gate.clone(),
    });
    rss::set_app_network(proxy_plan.http_proxy_url(), http_binding, vpn_gate.clone());
    let mut startup_network_problems: Vec<String> = Vec::new();
    // Enabled is the only switch; old URL-only settings stay off.
    let blocklist_active = settings.blocklist_enabled;
    let blocklist_path = if blocklist_active {
        let out = dir.join("blocklist.normalized.txt");
        let fetch = |url: &str| http.fetch_bytes_limit(url, 64 * 1024 * 1024);
        let url = settings.blocklist_url.trim().to_owned();
        // With automatic refresh a young saved copy is reused (one download
        // per interval) and an old one still beats blocking every peer when
        // the network is down.
        let from_web = !url.is_empty() || settings.blocklist_path.trim().starts_with("http");
        let prepared: Result<Option<PathBuf>, String> = if from_web && !http.is_open() {
            // Waiting for the VPN: the session is offline, so keep the saved
            // copy. Downloading is tried again at the restart.
            Ok(Some(out.clone()).filter(|p| p.is_file()))
        } else if settings.quiet.blocklist_auto_update && !url.is_empty() {
            let max_age = Duration::from_secs(
                u64::from(settings.quiet.blocklist_update_days.max(1)) * 86_400,
            );
            blocklist::prepare_with_cache(&url, &out, &fetch, max_age, std::time::SystemTime::now())
                .map(|(path, how)| {
                    match how {
                        blocklist::CacheUse::Fresh => {
                            settings.quiet.blocklist_updated_at = rss::now_unix();
                            if let Err(e) = store.save_settings(&settings) {
                                eprintln!("pixeltorrent: cannot record blocklist refresh: {e}");
                            }
                        }
                        blocklist::CacheUse::Cached => {}
                        blocklist::CacheUse::Stale(e) => startup_network_problems.push(format!(
                            "blocklist refresh failed ({e}); using the saved copy"
                        )),
                    }
                    Some(path)
                })
        } else {
            blocklist::prepare(
                true,
                &settings.blocklist_path,
                &settings.blocklist_url,
                &out,
                &fetch,
            )
        };
        match prepared {
            Ok(path) => {
                match path.as_deref() {
                    Some(p) => log::info!("blocklist ready: {}", p.display()),
                    None => log::info!("blocklist ready (nothing configured)"),
                }
                path
            }
            Err(e) => {
                // Fail closed: an enabled blocklist that cannot load blocks
                // every peer instead of letting traffic through.
                log::error!("blocklist failed, denying all peers: {e}");
                startup_network_problems.push(format!("blocklist failed ({e}); all peers blocked"));
                if let Err(we) = blocklist::write_normalized(&out, &blocklist::deny_all()) {
                    fatal(format!("cannot write fail-closed blocklist: {we}"));
                }
                Some(out)
            }
        }
    } else {
        None
    };
    let geoip = if settings.geoip_enabled {
        match geoip::GeoIp::open(std::path::Path::new(settings.geoip_db_path.trim())) {
            Ok(db) => {
                log::info!("geoip database loaded: {}", settings.geoip_db_path);
                Some(Arc::new(db))
            }
            Err(e) => {
                log::error!("geoip database unavailable: {e}");
                startup_network_problems.push(format!("geoip unavailable: {e}"));
                None
            }
        }
    } else {
        None
    };
    let mut session_config = SessionConfig::from_settings(&settings);
    session_config.blocklist_path = blocklist_path;
    let calendar_proxy = proxy_plan.clone();
    session_config.proxy = proxy_plan;
    session_config.geoip = geoip;
    session_config.fastresume_dir = Some(data_dir().join("fastresume"));
    session_config.dht_file = Some(own_dht_file(&dir, platform::shared_dht_file(&dir)));
    let save_dir = PathBuf::from(&settings.save_path);
    let started = match &vpn_resolution {
        Some(res) => vpn::start_session(session_config, res, vpn::check_binding, |config| {
            PeerSession::new_with_config(save_dir.clone(), config)
        })
        .map(|(backend, guard, problem)| (backend, Some(guard), problem)),
        None => PeerSession::new_with_config(save_dir.clone(), session_config)
            .map(|backend| (backend, None, None)),
    };
    let (mut backend, vpn_guard) = match started {
        Ok((b, guard, problem)) => {
            if let Some(problem) = problem {
                log::error!("{problem}");
                startup_network_problems.push(problem);
            }
            log::info!("torrent session started: save_path={}", settings.save_path);
            for problem in [b.dht_problem(), b.utp_problem()].into_iter().flatten() {
                log::error!("{problem}");
                startup_network_problems.push(problem.to_owned());
            }
            (b, guard)
        }
        Err(e) => fatal(format!("cannot start torrent session: {e}")),
    };
    if let Some(guard) = &vpn_guard {
        vpn_gate.store(guard.is_open(), Ordering::SeqCst);
    }
    backend.set_network_gate(vpn_gate.clone());
    // Speed caps are session-live (the session build does not apply them).
    {
        let (down, up) = commands::effective_caps(&settings);
        backend.apply_caps(down, up);
    }
    match store.load_trackers() {
        Ok(Some(raw)) => {
            let parsed = trackers::parse_tracker_list(&raw);
            log::info!("tracker list loaded: {} entries", parsed.len());
            backend.set_trackers(parsed);
        }
        Ok(None) => log::info!("no cached tracker list"),
        Err(e) => log::warn!("cannot load cached tracker list: {e}"),
    }
    let mut engine = Engine::new(backend.clone(), store.clone(), EngineCaps::from(&settings));
    engine.set_seeding(
        settings.share_ratio,
        settings.seed_time_mins.saturating_mul(60),
        settings.seed_remove,
    );
    // Before loading, so nothing starts while the VPN is away.
    engine.set_network_gate(vpn_gate.clone());
    let resume_warnings = match engine.load_resumes() {
        Ok(warnings) => warnings,
        Err(e) => {
            log::error!("skipping resume state: {e}");
            Vec::new()
        }
    };
    for warning in &resume_warnings {
        log::warn!("resume: {warning}");
    }
    let relocation_notice = match commands::recover_relocation(&store) {
        Ok(Some(note)) => {
            log::info!("relocation recovery: {note}");
            Some(format!("relocation: {note}"))
        }
        Ok(None) => None,
        Err(e) => {
            log::error!("relocation recovery failed: {}", e.message);
            Some(format!("relocation recovery failed: {}", e.message))
        }
    };
    let library_notice = match pixeltorrent::organize::recover(&store) {
        Ok(note) => note,
        Err(e) => Some(e),
    };
    if let Some(note) = &library_notice {
        log::warn!("library recovery: {note}");
    }
    // What the VPN paused in an earlier run; does nothing while it is away.
    let vpn_resumed = engine.resume_after_vpn();
    if vpn_resumed > 0 {
        log::info!("vpn: resumed {vpn_resumed} downloads");
    }
    log::info!(
        "resumes loaded: jobs={} warnings={}",
        engine.jobs().len(),
        resume_warnings.len()
    );
    let (request_tx, request_rx) = mpsc::channel::<WorkerRequest>();
    let (initial_stats, stats_notice) = match store.load_stats() {
        Ok(s) => (s, None),
        Err(e) => (
            stats::LifetimeStats::default(),
            Some(format!("lifetime stats unreadable, starting over: {e}")),
        ),
    };
    if let Some(notice) = &stats_notice {
        log::warn!("startup notice: {notice}");
    } else {
        log::info!("lifetime stats loaded");
    }
    let initial_stats = stats::StatsTracker::new(initial_stats, rss::now_unix());
    let (initial_automation, automation_notice) = match store.load_automation() {
        Ok(a) => (a, None),
        Err(e) => (
            Automation::default(),
            Some(format!("automation settings unreadable: {e}")),
        ),
    };
    if let Some(notice) = &automation_notice {
        log::warn!("startup notice: {notice}");
    }
    let (initial_tags, tags_notice) = match store.load_tags() {
        Ok(tags) => (tags, None),
        Err(e) => (Tags::default(), Some(format!("tags unreadable: {e}"))),
    };
    if let Some(notice) = &tags_notice {
        log::warn!("startup notice: {notice}");
    }
    let waiting_adds = AddQueue::restored(store.load_waiting_adds());
    let shared = Arc::new(Shared {
        engine: Mutex::new(engine),
        store: Mutex::new(store),
        backend,
        http,
        torrent_http,
        requests: Mutex::new(Some(request_tx)),
        library_backfill: AtomicBool::new(false),
        files: Mutex::new(None),
        files_window: Mutex::new(None),
        main_window: Mutex::new(None),
        add: Mutex::new(waiting_adds),
        add_window: Mutex::new(None),
        pending_groups: Mutex::default(),
        calendar: calendar_ui::State::default(),
        view: Mutex::new(ViewState {
            prefs: settings.ui.clone(),
            filter: String::new(),
            tag: String::new(),
        }),
        selected: Mutex::new(Selection::default()),
        pending_remove: Mutex::new(Vec::new()),
        removing: Arc::new(()),
        instance: Mutex::new(None),
        launched: Mutex::new(launch.items.clone()),
        tags: Mutex::new(initial_tags),
        held: Mutex::default(),
        refresh: Mutex::default(),
        stats: Mutex::new(initial_stats),
        dialog_guard: Mutex::new(pixeltorrent::missing::DialogGuard::new()),
        #[cfg(windows)]
        tray: Mutex::new(None),
        to_tray: AtomicBool::new(settings.quiet.minimize_to_tray),
        focused: AtomicBool::new(false),
        focus_changed_ms: AtomicU64::new(0),
        automation: Mutex::new(initial_automation),
        qp_pending: Mutex::new(None),
        qp_repair_pending: Mutex::new(None),
        gate: applock::Gate::new(initial_lock.enabled),
        unlock_busy: AtomicBool::new(false),
        lock_failures: AtomicU32::new(0),
        vpn_gate,
        vpn_applied: (
            settings.vpn_only,
            settings.vpn_adapter.clone(),
            settings.vpn_pause_feeds,
        ),
        vpn_restart: Default::default(),
        restart: AtomicBool::new(false),
        restart_minimized: AtomicBool::new(false),
    });

    calendar_ui::set_network(&shared, calendar_proxy, calendar_vpn);
    {
        let auto = automation_ui::current(&shared);
        shared.backend.set_sequential(auto.sequential);
        shared.backend.set_super_seed(auto.super_seed);
        shared.backend.set_encryption(auto.encryption);
        shared.backend.set_web_seeds(auto.web_seeds);
    }
    let window = Main::new().unwrap_or_else(|e| {
        log::error!("cannot create main window: {e}");
        panic!("slint window failed: {e}");
    });
    window.set_dark_theme(settings.ui.dark_theme);
    #[cfg(windows)]
    tray::set_dark(settings.ui.dark_theme);
    push_settings_to_ui(&window, &settings);
    window.set_lock_enabled(initial_lock.enabled);
    window.set_lock_damaged(initial_lock.damaged);
    window.set_locked(initial_lock.enabled);
    if initial_lock.damaged {
        window.set_lock_message(applock::DAMAGED_MESSAGE.into());
    }
    *lock_main(&shared) = Some(window.as_weak());
    {
        let engine = lock_engine(&shared);
        let store = lock_store(&shared);
        refresh(&window, &shared, &engine, &store);
    }
    let mut startup_problems: Vec<String> = Vec::new();
    startup_problems.extend(startup_network_problems);
    startup_problems.extend(lock_store(&shared).restore_notice().map(str::to_owned));
    if let Some(notice) = history_startup_notice {
        startup_problems.push(notice);
    }
    if let Some(notice) = settings_notice {
        startup_problems.push(notice);
    }
    if let Some(notice) = tags_notice {
        startup_problems.push(notice);
    }
    if let Some(notice) = automation_notice {
        startup_problems.push(notice);
    }
    for warning in &resume_warnings {
        startup_problems.push(format!("resume: {warning}"));
    }
    if let Some(notice) = relocation_notice {
        startup_problems.push(notice);
    }
    if let Some(notice) = library_notice {
        startup_problems.push(format!("library: {notice}"));
    }
    {
        let notes = lock_store(&shared).removal_notes();
        let mut held = lock_held(&shared);
        held.hold_notes(notes);
        for problem in &startup_problems {
            held.hold(problem);
        }
    }
    log::info!(
        "main window ready; startup_problems={}",
        startup_problems.len()
    );

    macro_rules! action {
        ($register:ident, $run:expr) => {{
            let weak = window.as_weak();
            let shared = shared.clone();
            window.$register(move |id| {
                let Some(w) = weak.upgrade() else { return };
                let mut engine = lock_engine(&shared);
                let store = lock_store(&shared);
                let id = id.to_string();
                match $run(&mut engine, &store, &id) {
                    Ok(()) => {
                        w.set_status("".into());
                        refresh(&w, &shared, &engine, &store);
                    }
                    Err(e) => report_cmd_error(
                        &w,
                        concat!("action ", stringify!($register), " failed"),
                        &e,
                    ),
                }
            });
        }};
    }
    action!(on_pause_job, |engine: &mut Engine<PeerSession>,
                           _: &Store,
                           id: &str| {
        commands::pause_job(engine, id)
    });
    action!(on_resume_job, |engine: &mut Engine<PeerSession>,
                            _: &Store,
                            id: &str| {
        commands::resume_job(engine, id)
    });
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_request_remove(move |id, delete_files| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() {
                return;
            }
            request_remove(&w, &shared, vec![id.to_string()], delete_files);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_confirm_remove(move || {
            let Some(w) = weak.upgrade() else { return };
            confirm_remove(&w, &shared);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_cancel_remove(move || {
            let Some(w) = weak.upgrade() else { return };
            cancel_remove(&w, &shared);
        });
    }
    action!(on_move_job_up, |engine: &mut Engine<PeerSession>,
                             _: &Store,
                             id: &str| {
        commands::move_job_up(engine, id)
    });
    action!(on_move_job_down, |engine: &mut Engine<PeerSession>,
                               _: &Store,
                               id: &str| {
        commands::move_job_down(engine, id)
    });

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_magnet(move |link| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            if link.trim().is_empty() {
                w.set_status("magnet link is empty".into());
                return;
            }
            // A bad link stays in the box, to be corrected.
            if let Err(e) = commands::check_magnet_new(&*lock_engine(&shared), &link) {
                report_cmd_error(&w, "command failed", &e);
                return;
            }
            w.set_magnet_link("".into());
            offer_add(&shared, PendingSource::Magnet(link), None);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_add_file(move || {
            let Some(_) = weak.upgrade() else { return };
            pick_and_open_add_file(&shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_files(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let id = id.to_string();
            let engine = lock_engine(&shared);
            match engine.file_list(&id) {
                Err(e) => {
                    let msg: CmdError = e.into();
                    report_cmd_error(&w, "command failed", &msg);
                }
                Ok(None) => w.set_status("file list not available yet".into()),
                Ok(Some(files)) => {
                    if files.len() <= 1 {
                        w.set_status("single-file torrent: nothing to choose".into());
                        return;
                    }
                    let checked: Vec<bool> = match engine.selected_files(&id) {
                        Ok(Some(only)) => (0..files.len()).map(|i| only.contains(&i)).collect(),
                        _ => vec![true; files.len()],
                    };
                    *lock_files(&shared) = Some(FileDialogState {
                        kind: FileDialogKind::Edit {
                            generation: engine.generation(&id).unwrap_or_default(),
                            id,
                        },
                        checked,
                        priority: vec![1; files.len()],
                        files,
                        fetching: false,
                    });
                    open_files_window(&shared);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_save_dir(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_save_path(dir.to_string_lossy().into_owned().into());
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_locate_files(move |id| reattach_job(&shared, id.to_string(), true));
    }

    {
        let shared = shared.clone();
        window.on_download_again(move |id| reattach_job(&shared, id.to_string(), false));
    }

    // `Engine::generation` of the torrent the location dialog is about.
    let location_job = Rc::new(std::cell::Cell::new(0));
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        let location_job = location_job.clone();
        window.on_open_location(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            match engine.details(id.as_ref()) {
                Ok(details) => {
                    location_job.set(engine.generation(&id).unwrap_or_default());
                    w.set_location_job_id(id);
                    w.set_location_name(details.job.name.into());
                    w.set_location_dir(details.save_dir.into());
                }
                Err(e) => report_error(&w, "set location", e),
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_location_browse(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut dialog = rfd::FileDialog::new();
            let current = w.get_location_dir().to_string();
            if !current.trim().is_empty() {
                dialog = dialog.set_directory(current);
            }
            if let Some(dir) = dialog.pick_folder() {
                w.set_location_dir(dir.to_string_lossy().into_owned().into());
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_set_location(move |job_id, dir, already_there| {
            let id = job_id.to_string();
            let dir = dir.to_string();
            let generation = location_job.get();
            let store = lock_store(&shared).clone();
            let shared = shared.clone();
            let mode = if already_there {
                commands::LocationMode::AlreadyThere
            } else {
                commands::LocationMode::Move
            };
            post_progress(
                &shared,
                if already_there {
                    format!("Verifying files at {dir}…")
                } else {
                    format!("Moving files to {dir}…")
                },
            );
            std::thread::spawn(move || {
                let result =
                    commands::set_location(&shared.engine, &store, &id, generation, &dir, mode);
                let status = match result {
                    Ok(outcome) => outcome.message,
                    Err(e) => format!("Set location failed: {}", e.message),
                };
                let main = lock_main(&shared).clone();
                let shared = shared.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = main.and_then(|m| m.upgrade()) {
                        let engine = lock_engine(&shared);
                        let store = lock_store(&shared);
                        refresh(&w, &shared, &engine, &store);
                        say(&w, &shared, status);
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        window.on_new_feed(move || {
            let Some(w) = weak.upgrade() else { return };
            reset_feed_form(&w);
            w.set_feed_form_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_edit_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let feeds = match store.load_feeds() {
                Ok(f) => f,
                Err(e) => {
                    report_error(&w, "feeds unreadable", e);
                    return;
                }
            };
            let id_str: &str = id.as_ref();
            let Some(feed) = feeds.into_iter().find(|f| f.id == id_str) else {
                w.set_status("feed not found".into());
                return;
            };
            reset_feed_form(&w);
            w.set_feed_form_mode("edit".into());
            w.set_feed_form_id(feed.id.into());
            w.set_feed_url(feed.url.into());
            w.set_feed_name(feed.name.into());
            w.set_follow_quality(feed.follow_quality.into());
            w.set_follow_folder(feed.rule_dir.into());
            w.set_follow_own_folder(feed.show_folders);
            w.set_feed_form_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_feed(move |id, url, name| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let saved = if id.is_empty() {
                commands::add_feed_subscription(&store, url.as_ref(), name.as_ref()).map(Some)
            } else {
                commands::set_feed_url(&store, id.as_ref(), url.as_ref())
                    .and_then(|()| commands::rename_feed(&store, id.as_ref(), name.as_ref()))
                    .map(|()| None)
            };
            let saved = saved.and_then(|new_id| {
                let target = new_id.clone().unwrap_or_else(|| id.to_string());
                commands::set_feed_follow_options(
                    &store,
                    &target,
                    w.get_follow_quality().as_ref(),
                    w.get_follow_folder().as_ref(),
                    w.get_follow_own_folder(),
                )?;
                Ok(new_id)
            });
            match saved {
                Ok(new_id) => {
                    if let Some(new_id) = new_id {
                        w.set_selected_feed_id(new_id.into());
                        w.set_selected_feed_entry("".into());
                    }
                    reset_feed_form(&w);
                    w.set_feed_form_open(false);
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => {
                    w.set_feed_form_error(e.message.clone().into());
                    report_cmd_error(&w, "command failed", &e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_remove_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            match commands::remove_feed(&store, id.as_ref()) {
                Ok(_) => {
                    if w.get_selected_feed_id() == id {
                        w.set_selected_feed_id("".into());
                        w.set_selected_feed_entry("".into());
                    }
                    w.set_status("".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if w.get_selected_feed_id() != id {
                w.set_selected_feed_entry("".into());
            }
            w.set_selected_feed_id(id);
            let store = lock_store(&shared);
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_relayout_detail(move || {
            let Some(w) = weak.upgrade() else { return };
            if w.get_feed_detail_has_item() {
                let title = w.get_feed_detail_title().to_string();
                set_detail_chips(&w, &title);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_feed_entry(move |key| {
            let Some(w) = weak.upgrade() else { return };
            w.set_selected_feed_entry(key.clone());
            // Selecting an item marks it read, clearing its unread dot.
            if let Some((feed_id, entry_key)) = split_feed_row_key(key.as_ref()) {
                let store = lock_store(&shared);
                if let Err(e) = store.mark_items_read(feed_id, &[entry_key.to_owned()]) {
                    report_error(&w, "mark read failed", e);
                    return;
                }
                if let Err(e) = update_feed_panel(&w, &store) {
                    report_error(&w, "feeds unreadable", e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_mark_items_read(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_selected_feed_id().to_string();
            let caches = match store.load_all_entry_caches() {
                Ok(c) => c,
                Err(e) => {
                    report_error(&w, "feeds unreadable", e);
                    return;
                }
            };
            for (feed_id, list) in &caches {
                if selected != "all" && selected != "unread" && feed_id != &selected {
                    continue;
                }
                let keys: Vec<String> = list.iter().map(|e| e.key.clone()).collect();
                if let Err(e) = store.mark_items_read(feed_id, &keys) {
                    report_error(&w, "mark read failed", e);
                    return;
                }
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_feed_entries(move |query| {
            let Some(w) = weak.upgrade() else { return };
            w.set_feed_item_query(query);
            let store = lock_store(&shared);
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_refresh_feeds(move || {
            let Some(w) = weak.upgrade() else { return };
            let id = lock_refresh(&shared).ask();
            let sent = lock_requests(&shared)
                .as_ref()
                .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(Some(id))).is_ok());
            if sent {
                w.set_status(commands::REFRESHING_FEEDS.into());
            } else {
                w.set_status("feed refresh failed: worker unavailable".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_downloader(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = commands::migrate_feed_rules(&store) {
                report_cmd_error_prefixed(&w, "rule migration failed", &e);
                return;
            }
            let _ = following::clean_series_titles(&store);
            if let Err(e) = refresh_dl_rules(&w, &store) {
                report_error(&w, "rules unreadable", e);
                return;
            }
            // Keep the previous selection when it still exists.
            if w.get_dl_selected_id().is_empty() || w.get_dl_selected_id() == DL_NEW_RULE_ID {
                w.set_dl_selected_id("".into());
                if let Ok(rules) = commands::list_rules(&store) {
                    if let Some(first) = rules.first() {
                        w.set_dl_selected_id(first.id.clone().into());
                    }
                }
            }
            let selected = w.get_dl_selected_id().to_string();
            if !selected.is_empty() {
                if let Err(e) = load_dl_editor(&w, &store, &selected) {
                    report_error(&w, "rules unreadable", e);
                    return;
                }
                if let Some(sid) = selected.strip_prefix(DL_SERIES_PREFIX) {
                    spawn_missing_count(weak.clone(), shared.clone(), sid.to_owned());
                }
            }
            w.set_dl_error("".into());
            w.set_dl_open(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_close_downloader(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_open(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_episode_history(move |prefixed_id| {
            let series_id = prefixed_id
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or(prefixed_id.as_str())
                .to_owned();
            spawn_episode_dialog(weak.clone(), shared.clone(), series_id, true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_episode_history_show_in_folder(move |path, reveal| {
            let Some(w) = weak.upgrade() else { return };
            let path = PathBuf::from(path.as_str());
            if path.exists() {
                let reveal_file = reveal && path.is_file();
                if let Err(e) = platform::open(&path, reveal_file) {
                    report_error(&w, "cannot open folder", e);
                }
            } else {
                w.set_status("The file is no longer there".into());
            }
        });
    }

    {
        let shared = shared.clone();
        window.on_episode_dialog_closed(move || {
            let _ = lock_dialog_guard(&shared).closed();
        });
    }

    {
        // Missing-list actions do their disk work on a worker thread with
        // the buttons disabled meanwhile (episode-action-busy), then
        // refresh the dialog without reopening a closed one.
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_download(move |episode_key, feed_id, entry_key| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            let feed_id = feed_id.to_string();
            let entry_key = entry_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    // One lock scope (engine, then store): the job
                    // snapshot and the shows are read consistently.
                    let engine = lock_engine(&shared);
                    let jobs = jobs_snapshot(&engine);
                    let store = lock_store(&shared);
                    pixeltorrent::missing::queue_explicit_download(
                        &store,
                        &series_id,
                        &feed_id,
                        &entry_key,
                        &episode_key,
                        &jobs,
                    )
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(true) => {
                            say(
                                &w,
                                &shared,
                                "Queued — the next poll will download it.".to_owned(),
                            );
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Ok(false) => say(&w, &shared, "Already queued.".to_owned()),
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_toggle_skip(move |episode_key, skipped| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    let engine = lock_engine(&shared);
                    let jobs = jobs_snapshot(&engine);
                    let store = lock_store(&shared);
                    pixeltorrent::missing::set_episode_skipped(
                        &store,
                        &series_id,
                        &episode_key,
                        skipped,
                        &jobs,
                    )
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(()) => {
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_retry(move |episode_key| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let episode_key = episode_key.to_string();
            std::thread::spawn(move || {
                let result = {
                    let store = lock_store(&shared);
                    pixeltorrent::missing::retry_explicit_request(&store, &series_id, &episode_key)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(true) => {
                            say(
                                &w,
                                &shared,
                                "Queued — the next poll will download it.".to_owned(),
                            );
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Ok(false) => say(&w, &shared, "Nothing to retry.".to_owned()),
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_missing_resume_job(move |job_id| {
            let Some(w) = weak.upgrade() else { return };
            let series_id = w.get_episode_history_series_id().to_string();
            if series_id.is_empty() || w.get_episode_action_busy() {
                return;
            }
            let token_start = lock_dialog_guard(&shared).current();
            w.set_episode_action_busy(true);
            let shared = shared.clone();
            let weak = weak.clone();
            let job_id = job_id.to_string();
            std::thread::spawn(move || {
                let result = {
                    let mut engine = lock_engine(&shared);
                    commands::resume_job(&mut engine, &job_id)
                };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    w.set_episode_action_busy(false);
                    match result {
                        Ok(()) => {
                            let may_reload = {
                                let g = lock_dialog_guard(&shared);
                                g.may_reload(token_start, &series_id)
                            };
                            if may_reload {
                                spawn_episode_dialog(
                                    weak.clone(),
                                    shared.clone(),
                                    series_id,
                                    false,
                                );
                            }
                        }
                        Err(e) => say_cmd_error(&w, &shared, "missing episode", &e),
                    }
                });
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_add_rule(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = load_new_dl_editor(&w, &store) {
                w.set_status(format!("rule draft failed: {e}").into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_select_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = load_dl_editor(&w, &store, id.as_ref()) {
                report_error(&w, "rules unreadable", e);
            } else if let Some(sid) = id.as_str().strip_prefix(DL_SERIES_PREFIX) {
                spawn_missing_count(weak.clone(), shared.clone(), sid.to_owned());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let enabled = !w
                .get_dl_rules()
                .iter()
                .find(|r| r.id == id)
                .is_some_and(|r| r.enabled);
            let toggled = match id.strip_prefix(DL_SERIES_PREFIX) {
                Some(series_id) => following::set_monitored(&store, series_id, enabled),
                None => commands::toggle_rule(&store, id.as_ref(), enabled),
            };
            match toggled {
                Ok(()) => {
                    if let Err(e) = refresh_dl_rules(&w, &store) {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_delete_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() || id == DL_NEW_RULE_ID {
                return;
            }
            let store = lock_store(&shared);
            let removed = match id.strip_prefix(DL_SERIES_PREFIX) {
                // Deleting a followed show removes it from the app's list;
                // what it already downloaded stays on disk.
                Some(series_id) => commands::remove_series(&store, series_id),
                None => commands::remove_rule(&store, id.as_ref()),
            };
            match removed {
                Ok(_) => {
                    w.set_dl_selected_id("".into());
                    if let Err(e) = refresh_dl_rules(&w, &store) {
                        report_error(&w, "rules unreadable", e);
                        return;
                    }
                    if let Ok(rules) = commands::list_rules(&store) {
                        if let Some(first) = rules.first() {
                            let first_id = first.id.clone();
                            w.set_dl_selected_id(first_id.clone().into());
                            if let Err(e) = load_dl_editor(&w, &store, &first_id) {
                                report_error(&w, "rules unreadable", e);
                            }
                        }
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_duplicate_rule(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if id.is_empty() || id == DL_NEW_RULE_ID {
                return;
            }
            if id.starts_with(DL_SERIES_PREFIX) {
                w.set_status("A followed show cannot be duplicated.".into());
                return;
            }
            let store = lock_store(&shared);
            match commands::duplicate_rule(&store, id.as_ref()) {
                Ok(new_id) => {
                    w.set_dl_selected_id(new_id.clone().into());
                    if let Err(e) = refresh_dl_rules(&w, &store)
                        .and_then(|()| load_dl_editor(&w, &store, &new_id))
                    {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_save_rule(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let saved = if w.get_dl_selected_id().starts_with(DL_SERIES_PREFIX) {
                save_series_editor(&w, &store)
            } else {
                save_dl_editor(&w, &store)
            };
            match saved {
                Ok(id) => {
                    w.set_dl_selected_id(id.clone().into());
                    w.set_dl_error("".into());
                    if let Err(e) =
                        refresh_dl_rules(&w, &store).and_then(|()| load_dl_editor(&w, &store, &id))
                    {
                        report_error(&w, "rules unreadable", e);
                    }
                }
                Err(e) => {
                    w.set_dl_error(e.message.clone().into());
                    report_cmd_error(&w, "command failed", &e);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_open_manager(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
            let store = lock_store(&shared);
            match refresh_quality_presets(&w, &store) {
                Ok(()) => {
                    let current = w.get_dl_preset_id().to_string();
                    let first = store
                        .load_quality_presets()
                        .unwrap_or_default()
                        .into_iter()
                        .next()
                        .map(|p| p.id);
                    if !current.is_empty() {
                        if let Err(e) = qp_select_preset(&w, &store, &current) {
                            qp_report(&w, &e);
                        }
                    } else if let Some(id) = first {
                        if let Err(e) = qp_select_preset(&w, &store, &id) {
                            qp_report(&w, &e);
                        }
                    } else {
                        qp_new_form(&w);
                    }
                    w.set_qp_note("".into());
                }
                Err(e) => qp_report(&w, &e),
            }
            w.set_qp_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_close(move || {
            let Some(w) = weak.upgrade() else { return };
            let dirty = {
                let store = lock_store(&shared);
                qp_dirty(&w, &store)
            };
            if dirty {
                w.set_qp_close_ask(true);
                return;
            }
            w.set_qp_close_ask(false);
            w.set_qp_open(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_discard_close(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
            w.set_qp_open(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_keep_open(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_qp_close_ask(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_save_as(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match qp_profile_from_dl_editor(&w, &store) {
                Ok(profile) => {
                    qp_new_form(&w);
                    qp_set_fields(&w, &profile);
                    w.set_qp_note(
                        "These are the current show's quality values (including unsaved editor changes). Name the preset, choose Create preset, then tick shows below to assign it."
                            .into(),
                    );
                }
                Err(e) => qp_report(&w, &e),
            }
            w.set_qp_open(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_new(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            qp_new_form(&w);
            w.set_qp_note("".into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_select(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            if let Err(e) = qp_select_preset(&w, &store, &id) {
                qp_report(&w, &e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_create(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let profile = match qp_profile_from_window(&w) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e),
            };
            match commands::create_quality_preset(&store, w.get_qp_name().as_str(), &profile) {
                Ok(preset) => {
                    if let Err(e) = qp_select_preset(&w, &store, &preset.id) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(
                        format!(
                            "Preset \"{}\" created. Tick shows below to assign it to them.",
                            preset.name
                        )
                        .into(),
                    );
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_save(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || id.is_empty() {
                return qp_report(&w, "Choose a preset first, or create a new one.");
            }
            let profile = match qp_profile_from_window(&w) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e),
            };
            let presets = match commands::list_quality_presets(&store) {
                Ok(p) => p,
                Err(e) => return qp_report(&w, &e.message),
            };
            let Some(stored) = presets.iter().find(|p| p.id == id) else {
                let _ = refresh_quality_presets(&w, &store);
                return qp_report(&w, "That preset no longer exists.");
            };
            // Value edits name every affected show and wait for confirmation;
            // a rename alone applies straight away.
            if profile != stored.profile {
                match commands::preview_quality_preset_change(
                    &store,
                    &id,
                    w.get_qp_name().as_str(),
                    &profile,
                ) {
                    Ok(pending) if !pending.affected_ids.is_empty() => {
                        w.set_qp_confirm_text(pending.confirm_text().into());
                        w.set_qp_confirm_delete(false);
                        *lock_qp_pending(&shared) = Some(pending);
                        w.set_qp_error("".into());
                        return;
                    }
                    Ok(_) => {}
                    Err(e) => return qp_report(&w, &e.message),
                }
            }
            match commands::update_quality_preset(&store, &id, w.get_qp_name().as_str(), &profile) {
                Ok(preset) => {
                    w.set_qp_note(format!("Preset \"{}\" saved.", preset.name).into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_delete(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let store = lock_store(&shared);
            let id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || id.is_empty() {
                return qp_report(&w, "Choose a preset first.");
            }
            match commands::preview_quality_preset_delete(&store, &id) {
                Ok(pending) => {
                    w.set_qp_confirm_text(pending.confirm_text().into());
                    w.set_qp_confirm_delete(true);
                    *lock_qp_pending(&shared) = Some(pending);
                    w.set_qp_error("".into());
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let pending = lock_qp_pending(&shared).clone();
            let Some(pending) = pending else {
                w.set_qp_confirm_text("".into());
                return;
            };
            match commands::confirm_quality_preset_change(&store, &pending) {
                Ok(pixeltorrent::quality_presets::ConfirmResult::Applied(titles)) => {
                    *lock_qp_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    if pending.is_delete() {
                        let note = if titles.is_empty() {
                            "Preset deleted.".to_owned()
                        } else {
                            format!(
                                "Preset deleted. These shows keep their current quality values: {}.",
                                titles.join(", ")
                            )
                        };
                        qp_new_form(&w);
                        w.set_qp_note(note.into());
                    } else {
                        w.set_qp_note(format!("Preset \"{}\" saved.", pending.name).into());
                    }
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Ok(pixeltorrent::quality_presets::ConfirmResult::Changed {
                    kind,
                    pending: None,
                }) => {
                    let _ = kind;
                    *lock_qp_pending(&shared) = None;
                    w.set_qp_confirm_text("".into());
                    w.set_qp_confirm_ids("".into());
                    w.set_qp_confirm_delete(false);
                    w.set_qp_note(
                        "That preset was deleted meanwhile. Nothing was changed.".into(),
                    );
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Ok(pixeltorrent::quality_presets::ConfirmResult::Changed {
                    kind,
                    pending: Some(new_pending),
                }) => {
                    let text = pixeltorrent::quality_presets::changed_confirm_text(
                        &kind,
                        &new_pending,
                    );
                    w.set_qp_confirm_delete(new_pending.is_delete());
                    w.set_qp_confirm_text(text.into());
                    *lock_qp_pending(&shared) = Some(*new_pending);
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_cancel_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_qp_pending(&shared) = None;
            w.set_qp_confirm_text("".into());
            w.set_qp_confirm_ids("".into());
            w.set_qp_confirm_delete(false);
        });
    }

    {
        let weak = window.as_weak();
        window.on_qp_stage_show(move |series_id, on| {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            if !w.get_qp_damaged_text().is_empty() {
                return;
            }
            if w.get_qp_custom() || w.get_qp_selected_id().is_empty() {
                return;
            }
            qp_stage_show(&w, &series_id, on);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_apply_shows(move || {
            let Some(w) = weak.upgrade() else { return };
            if qp_blocked(&w) {
                return;
            }
            let preset_id = w.get_qp_selected_id().to_string();
            if w.get_qp_custom() || preset_id.is_empty() {
                return;
            }
            let desired: Vec<(String, bool)> = w
                .get_qp_shows()
                .iter()
                .filter(|r| r.pending != r.linked)
                .map(|r| (r.id.to_string(), r.pending))
                .collect();
            if desired.is_empty() {
                return;
            }
            let store = lock_store(&shared);
            let count = desired.len();
            match commands::apply_quality_preset_shows(&store, &preset_id, &desired) {
                Ok(_) => {
                    w.set_qp_note(format!("Shows updated ({count} change(s) applied).").into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                    }
                }
                Err(e) => {
                    let _ = refresh_quality_presets(&w, &store);
                    qp_report(&w, &e.message);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_ask(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match commands::preview_repair(&store) {
                Ok(pending) => {
                    w.set_qp_repair_text(pending.confirm_text().into());
                    *lock_qp_repair_pending(&shared) = Some(pending);
                }
                Err(e) => qp_report(&w, &e.message),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let pending = lock_qp_repair_pending(&shared).clone();
            let Some(pending) = pending else {
                w.set_qp_repair_text("".into());
                return;
            };
            match commands::confirm_repair(&store, &pending) {
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::Applied(outcome)) => {
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_repair_text("".into());
                    let mut note = if outcome.unlinked_titles.is_empty() {
                        "Presets repaired. No shows were unlinked.".to_owned()
                    } else {
                        format!(
                            "Presets repaired. These shows became Custom and kept their values: {}.",
                            outcome.unlinked_titles.join(", ")
                        )
                    };
                    if let Some(p) = &outcome.preserved {
                        note.push_str(&format!(
                            " A copy of the damaged file is at {}.",
                            p.display()
                        ));
                    }
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(note.into());
                    if let Some(first) = outcome.presets.first() {
                        if let Err(e) = qp_select_preset(&w, &store, &first.id) {
                            qp_report(&w, &e);
                        }
                    } else {
                        qp_new_form(&w);
                    }
                }
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::NotNeeded(_)) => {
                    *lock_qp_repair_pending(&shared) = None;
                    w.set_qp_repair_text("".into());
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_note(
                        "No repair is needed any more — the preset file is healthy again."
                            .into(),
                    );
                }
                Ok(pixeltorrent::quality_presets::RepairConfirmResult::Changed(new_pending)) => {
                    let text = format!(
                        "The preset file changed while you were deciding. {}",
                        new_pending.confirm_text()
                    );
                    *lock_qp_repair_pending(&shared) = Some(*new_pending);
                    if let Err(e) = refresh_quality_presets(&w, &store) {
                        qp_report(&w, &e);
                        return;
                    }
                    w.set_qp_repair_text(text.into());
                }
                Err(e) => {
                    let _ = refresh_quality_presets(&w, &store);
                    qp_report(&w, &e.message);
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_repair_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_qp_repair_pending(&shared) = None;
            w.set_qp_repair_text("".into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_qp_cancel_staged(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = refresh_quality_presets(&w, &store) {
                qp_report(&w, &e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_assign_preset(move |preset_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_dl_selected_id().to_string();
            let series_id = selected
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or_default()
                .to_owned();
            if series_id.is_empty() {
                return;
            }
            // Assigning copies the preset's values into the editor, so ask
            // first when the editor holds unsaved quality edits; unlinking
            // (Custom) never discards them and needs no ask.
            if !preset_id.is_empty() {
                let stored = store
                    .load_series()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|s| s.id == series_id);
                if let Some(s) = stored {
                    if dl_quality_edited(&w, &s.profile) {
                        w.set_dl_preset_pending(preset_id.to_string().into());
                        w.set_dl_preset_ask(true);
                        return;
                    }
                }
            }
            if let Err(e) = dl_do_assign(&w, &store, &series_id, &preset_id) {
                w.set_dl_error(e.into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_assign_preset_confirm(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            let selected = w.get_dl_selected_id().to_string();
            let series_id = selected
                .strip_prefix(DL_SERIES_PREFIX)
                .unwrap_or_default()
                .to_owned();
            let preset_id = w.get_dl_preset_pending().to_string();
            w.set_dl_preset_pending("".into());
            w.set_dl_preset_ask(false);
            if series_id.is_empty() || preset_id.is_empty() {
                return;
            }
            if let Err(e) = dl_do_assign(&w, &store, &series_id, &preset_id) {
                w.set_dl_error(e.into());
            }
        });
    }

    {
        let weak = window.as_weak();
        window.on_dl_assign_preset_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_preset_pending("".into());
            w.set_dl_preset_ask(false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_field_changed(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            if let Err(e) = refresh_dl_preview(&w, &store) {
                report_error(&w, "preview failed", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_facet(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<FacetRow> = w
                .get_dl_facets()
                .iter()
                .map(|mut r| {
                    if r.index == index {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            set_dl_facet_rows(&w, rows);
            let store = lock_store(&shared);
            apply_simple_facets(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_toggle_dl_feed(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<DlFeedRow> = w
                .get_dl_feeds()
                .iter()
                .map(|mut r| {
                    if r.id == id {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            w.set_dl_feeds(ModelRc::new(Rc::new(VecModel::from(rows))));
            let store = lock_store(&shared);
            // New feed scope means new facet options (ticks preserved).
            if let Err(e) =
                rebuild_dl_facets(&w, &store).and_then(|()| refresh_dl_preview(&w, &store))
            {
                report_error(&w, "rules unreadable", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_dl_suggest_pick(move |text| {
            let Some(w) = weak.upgrade() else { return };
            w.set_dl_show(text);
            let store = lock_store(&shared);
            if let Err(e) = refresh_dl_preview(&w, &store) {
                report_error(&w, "preview failed", e);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_job(move |id, toggle, range| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.click(&shown_job_ids(&w), &id, toggle, range);
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_for_menu(move |id| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.menu(&id);
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_select_all_shown(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let mut sel = lock_selected(&shared).clone();
            sel.all(&shown_job_ids(&w));
            apply_selection(&w, &shared, sel);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_job_menu(move || {
            let Some(w) = weak.upgrade() else { return };
            refresh_selection_tag_menu(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_pause_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_pause_resume(&w, &shared, true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_resume_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_pause_resume(&w, &shared, false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_request_remove_selection(move |delete_files| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            request_remove(&w, &shared, selected_ids(&w), delete_files);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_force_recheck_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            run_selection_recheck(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_tag_selection(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let ids = selected_ids(&w);
            if ids.is_empty() {
                return;
            }
            let assign = {
                let tags = lock_tags(&shared);
                !ids.iter().all(|id| tags.is_assigned(id, tag.as_ref()))
            };
            let outcome = {
                let store = lock_store(&shared);
                let outcome = commands::set_jobs_tag(&store, &ids, tag.as_ref(), assign);
                if let Ok(tags) = store.load_tags() {
                    *lock_tags(&shared) = tags;
                }
                outcome
            };
            for e in &outcome.errors {
                log::error!("tag update failed: [{}] {}", e.code, e.message);
            }
            let summary = commands::bulk_summary(
                if assign { "Tagged" } else { "Untagged" },
                outcome.changed,
                &outcome.errors,
            );
            w.set_status(summary.into());
            refresh_selection_tag_menu(&w, &shared);
            refresh_shows(&w, &lock_store(&shared));
            set_search_tag_options(&w, &lock_store(&shared));
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_create_tag_selection(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() {
                return;
            }
            let ids = selected_ids(&w);
            if ids.is_empty() {
                return;
            }
            let result = {
                let store = lock_store(&shared);
                let result = commands::create_jobs_tag(&store, &ids, tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok((name, count)) => {
                    w.set_tag_input("".into());
                    w.set_status(
                        format!(
                            "Tagged {count} torrent{} with {name}",
                            if count == 1 { "" } else { "s" }
                        )
                        .into(),
                    );
                    refresh_selection_tag_menu(&w, &shared);
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_job_smart(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_job_smart(&w, &shared, id.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        window.on_open_file_path(move |path| {
            let Some(w) = weak.upgrade() else { return };
            let path = PathBuf::from(path.as_str());
            if path.is_file() {
                open_file(&w, &path);
            } else {
                w.set_status("The file is no longer there".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_job(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_or_reveal_job(&w, &shared, id.as_ref(), false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_show_in_folder(move |id| {
            let Some(w) = weak.upgrade() else { return };
            open_or_reveal_job(&w, &shared, id.as_ref(), true);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_tag(move |id, tag| {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                let result = commands::toggle_job_tag(&store, id.as_ref(), tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok(_) => {
                    w.set_status("".into());
                    refresh_tag_menu(&w, &shared, id.as_ref());
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_copy(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let fields = {
                let engine = lock_engine(&shared);
                commands::copy_fields(&engine, id.as_ref())
            };
            let f = fields.unwrap_or_default();
            w.set_copy_name(f.name.into());
            w.set_copy_hash(f.info_hash.into());
            w.set_copy_magnet(f.magnet.into());
            w.set_copy_path(f.content_path.into());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_copy_field(move |id, field| {
            let Some(w) = weak.upgrade() else { return };
            let fields = {
                let engine = lock_engine(&shared);
                commands::copy_fields(&engine, id.as_ref())
            };
            let fields = match fields {
                Ok(f) => f,
                Err(e) => {
                    report_cmd_error(&w, "copy failed", &e);
                    return;
                }
            };
            let (label, text) = match field.as_ref() {
                "name" => ("name", fields.name),
                "hash" => ("info hash", fields.info_hash),
                "magnet" => ("magnet link", fields.magnet),
                "path" => ("content path", fields.content_path),
                _ => return,
            };
            if text.is_empty() {
                w.set_status("Nothing to copy".into());
                return;
            }
            #[cfg(windows)]
            let copied = pixeltorrent::clipboard::set_text(&text);
            #[cfg(unix)]
            let copied = platform::copy_text(&text);
            match copied {
                Ok(()) => w.set_status(format!("Copied {label}").into()),
                Err(e) => w.set_status(format!("Clipboard unavailable: {e}").into()),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_create_tag(move |id, tag| {
            let Some(w) = weak.upgrade() else { return };
            let result = {
                let store = lock_store(&shared);
                let result = commands::create_job_tag(&store, id.as_ref(), tag.as_ref());
                if result.is_ok() {
                    if let Ok(tags) = store.load_tags() {
                        *lock_tags(&shared) = tags;
                    }
                }
                result
            };
            match result {
                Ok(_) => {
                    w.set_tag_input("".into());
                    w.set_status("".into());
                    refresh_tag_menu(&w, &shared, id.as_ref());
                    refresh_shows(&w, &lock_store(&shared));
                    set_search_tag_options(&w, &lock_store(&shared));
                    recompute_jobs(&w, &shared);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_file(move |id, index, enabled| {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            match commands::set_file_enabled(&mut engine, id.as_ref(), index as usize, enabled) {
                Ok(()) => {
                    w.set_status("".into());
                    push_details(&w, &shared, &engine, id.as_ref());
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_clear_selection(move || {
            let Some(w) = weak.upgrade() else { return };
            *lock_selected(&shared) = Selection::default();
            clear_details(&w);
            recompute_jobs(&w, &shared);
            refresh_selection_tag_menu(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_filter_changed(move |text| {
            let Some(w) = weak.upgrade() else { return };
            {
                let mut view = lock_view(&shared);
                view.filter = text.to_string();
            }
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_filter_changed(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let key = StatusFilter::from_key(key.as_ref()).as_key().to_owned();
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.status_filter = key;
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_status_menu(move |key| {
            let Some(w) = weak.upgrade() else { return };
            prepare_status_menu(&w, &shared, key.as_ref());
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_start(move |key| {
            let Some(w) = weak.upgrade() else { return };
            run_status_bulk(&w, &shared, key.as_ref(), true);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_stop(move |key| {
            let Some(w) = weak.upgrade() else { return };
            run_status_bulk(&w, &shared, key.as_ref(), false);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_status_bulk_remove_request(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let ids = status_visible_ids(&shared, key.as_ref());
            request_remove(&w, &shared, ids, false);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sort_field_selected(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let field = SortField::from_key(key.as_ref());
            let prefs = {
                let mut view = lock_view(&shared);
                if view.prefs.sort_by == field.as_key() {
                    view.prefs.sort_desc = !view.prefs.sort_desc;
                } else {
                    view.prefs.sort_by = field.as_key().to_owned();
                    view.prefs.sort_desc = field.default_desc();
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_sort_direction_toggled(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.sort_desc = !view.prefs.sort_desc;
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_compact_view(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.compact_view = !view.prefs.compact_view;
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_column_toggled(move |key, visible| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                if !commands::set_column_visible(&mut view.prefs, key.as_ref(), visible) {
                    return;
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_column_dropped(move |source, x, name_width| {
            let Some(w) = weak.upgrade() else { return };
            let columns = w.get_torrent_columns();
            let Some(target) = columns
                .iter()
                .find(|column| {
                    let start =
                        column.fixed_offset + if column.after_name { name_width } else { 0.0 };
                    let width = if column.key == "name" {
                        name_width
                    } else {
                        column.fixed_width
                    };
                    x < start + width + 3.0
                })
                .or_else(|| columns.iter().last())
            else {
                return;
            };
            let prefs = {
                let mut view = lock_view(&shared);
                if !commands::move_column(&mut view.prefs, source.as_ref(), target.key.as_ref()) {
                    return;
                }
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_resize_columns(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let jobs = lock_engine(&shared).jobs();
                let mut view = lock_view(&shared);
                view.prefs.col_widths = commands::autofit_column_widths(&jobs);
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_reset_columns(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                commands::reset_columns(&mut view.prefs);
                view.prefs.clone()
            };
            persist_prefs(&shared, &w, &prefs);
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut engine = lock_engine(&shared);
            let store = lock_store(&shared);
            let stored = store.load_settings().unwrap_or_default();
            let input = commands::SettingsInput {
                poll_secs: w.get_poll_secs().to_string(),
                save_path: w.get_save_path().to_string(),
                down_cap: w.get_down_cap().to_string(),
                up_cap: w.get_up_cap().to_string(),
                alt_down_cap: w.get_alt_down_cap().to_string(),
                alt_up_cap: w.get_alt_up_cap().to_string(),
                speed_reduced: w.get_speed_reduced(),
                per_torrent_cap: w.get_per_torrent_cap().to_string(),
                total_cap: w.get_total_cap().to_string(),
                max_active: w.get_max_active().to_string(),
                share_ratio: w.get_share_ratio().to_string(),
                seed_time_mins: w.get_seed_time().to_string(),
                seed_remove: w.get_seed_remove(),
                listen_enabled: w.get_listen_enabled(),
                listen_port: w.get_listen_port().to_string(),
                upnp: w.get_upnp_enabled(),
                ipv4_only: w.get_ipv4_only(),
                utp_enabled: w.get_utp_enabled(),
                dht_enabled: w.get_dht_enabled(),
                lsd_enabled: w.get_lsd_enabled(),
                disable_trackers: w.get_disable_trackers(),
                tracker_interval_secs: w.get_tracker_interval().to_string(),
                blocklist_url: w.get_blocklist_url().to_string(),
                natpmp_enabled: w.get_natpmp_enabled(),
                proxy_url: w.get_proxy_url().to_string(),
                proxy_all: w.get_proxy_all(),
                vpn_only: w.get_vpn_only(),
                vpn_adapter: usize::try_from(w.get_vpn_adapter_index())
                    .ok()
                    .and_then(|i| w.get_vpn_adapter_values().row_data(i))
                    .map_or(stored.vpn_adapter, |name| name.to_string()),
                vpn_pause_feeds: w.get_vpn_pause_feeds(),
                blocklist_enabled: w.get_blocklist_enabled(),
                blocklist_path: w.get_blocklist_path().to_string(),
                geoip_enabled: w.get_geoip_enabled(),
                geoip_db_path: w.get_geoip_db_path().to_string(),
                start_paused: w.get_start_paused(),
                tracker_url: w.get_tracker_url().to_string(),
                content_layout: w.get_content_layout_default().to_string(),
            };
            match commands::apply_settings(&mut engine, &store, &input) {
                Ok(saved) => {
                    push_settings_to_ui(&w, &saved);
                    let (only, adapter, feeds) = &shared.vpn_applied;
                    w.set_vpn_restart_needed(
                        saved.vpn_only != *only
                            || saved.vpn_only
                                && (saved.vpn_adapter != *adapter
                                    || saved.vpn_pause_feeds != *feeds),
                    );
                    lock_view(&shared).prefs = saved.ui;
                    w.set_status("Settings saved".into());
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_theme(move |dark| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.dark_theme = dark;
                view.prefs.clone()
            };
            w.set_dark_theme(dark);
            #[cfg(windows)]
            tray::set_dark(dark);
            if let Some(a) = lock_add_window(&shared).clone().and_then(|a| a.upgrade()) {
                a.set_dark_theme(dark);
            }
            if let Some(f) = lock_files_window(&shared).clone().and_then(|f| f.upgrade()) {
                f.set_dark_theme(dark);
            }
            persist_prefs(&shared, &w, &prefs);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_unlock_app(move |pin| {
            let Some(w) = weak.upgrade() else { return };
            if !shared.is_locked() || shared.unlock_busy.swap(true, Ordering::SeqCst) {
                return;
            }
            let pin = pin.to_string();
            let store = lock_store(&shared).clone();
            w.set_unlock_busy(true);
            w.set_lock_message("Unlocking…".into());
            let weak = w.as_weak();
            let shared = shared.clone();
            std::thread::spawn(move || {
                let result = commands::lock_verify(&store, &pin);
                match result {
                    commands::UnlockResult::WrongPin => {
                        let failures = shared.lock_failures.fetch_add(1, Ordering::SeqCst) + 1;
                        let delay = applock::unlock_delay(failures);
                        let msg = applock::wrong_try_text(delay);
                        let weak_msg = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(w) = weak_msg.upgrade() {
                                w.set_unlock_pin("".into());
                                w.set_lock_message(msg.into());
                            }
                        });
                        if !delay.is_zero() {
                            std::thread::sleep(delay);
                        }
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            if let Some(w) = weak.upgrade() {
                                w.set_unlock_busy(false);
                                w.set_lock_message(applock::wrong_try_text(Duration::ZERO).into());
                            }
                        });
                    }
                    commands::UnlockResult::Unlocked | commands::UnlockResult::NotEnabled => {
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            let Some(w) = weak.upgrade() else { return };
                            unlock_window(&w, &shared);
                        });
                    }
                    commands::UnlockResult::Damaged => {
                        let _ = slint::invoke_from_event_loop(move || {
                            shared.unlock_busy.store(false, Ordering::SeqCst);
                            if let Some(w) = weak.upgrade() {
                                w.set_unlock_busy(false);
                                w.set_unlock_pin("".into());
                                w.set_lock_message(applock::DAMAGED_MESSAGE.into());
                            }
                        });
                    }
                }
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_enable(move |pin, confirm| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, true, "App lock is on.", move |store| {
                commands::lock_enable(store, &pin, &confirm)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_change(move |current, new, confirm| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, true, "PIN changed.", move |store| {
                commands::lock_change(store, &current, &new, &confirm)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_disable(move |current| {
            let Some(w) = weak.upgrade() else { return };
            change_lock(&w, &shared, false, "App lock is off.", move |store| {
                commands::lock_disable(store, &current)
            });
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_lock_now(move || {
            let Some(w) = weak.upgrade() else { return };
            lock_window(&w, &shared);
        });
    }

    wire_qb_import(&window, &shared);
    wire_quiet(&window, &shared);
    wire_settings_search(&window);

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_toggle_speed_mode(move || {
            let Some(w) = weak.upgrade() else { return };
            // Store first, guard released before the engine lock is taken.
            let settings = {
                let store = lock_store(&shared);
                commands::toggle_speed_mode(store)
            };
            match settings {
                Ok(settings) => {
                    let (down, up) = commands::effective_caps(&settings);
                    let engine = lock_engine(&shared);
                    engine.backend().apply_caps(down, up);
                    push_caps_to_ui(&w, &settings);
                    let store = lock_store(&shared);
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_speed_mode(move |reduced| {
            let Some(w) = weak.upgrade() else { return };
            let mut settings = {
                let store = lock_store(&shared);
                match store.load_settings() {
                    Ok(s) => s,
                    Err(e) => {
                        report_error(&w, "cannot load settings", e);
                        return;
                    }
                }
            };
            if settings.speed_reduced == reduced {
                return;
            }
            settings.speed_reduced = reduced;
            let saved = {
                let store = lock_store(&shared);
                commands::save_settings(&store, &settings)
            };
            match saved {
                Ok(()) => {
                    let (down, up) = commands::effective_caps(&settings);
                    let engine = lock_engine(&shared);
                    engine.backend().apply_caps(down, up);
                    push_caps_to_ui(&w, &settings);
                    let store = lock_store(&shared);
                    refresh(&w, &shared, &engine, &store);
                }
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_prepare_speed_menu(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match store.load_settings() {
                Ok(s) => {
                    w.set_preset_down(s.down_cap_kbps.to_string().into());
                    w.set_preset_up(s.up_cap_kbps.to_string().into());
                    w.set_preset_alt_down(s.alt_down_cap_kbps.to_string().into());
                    w.set_preset_alt_up(s.alt_up_cap_kbps.to_string().into());
                }
                Err(e) => report_error(&w, "cannot load settings", e),
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_save_speed_preset(move || -> bool {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            let saved = {
                let store = lock_store(&shared);
                commands::save_speed_presets(
                    &store,
                    &w.get_preset_down(),
                    &w.get_preset_up(),
                    &w.get_preset_alt_down(),
                    &w.get_preset_alt_up(),
                )
            };
            match saved {
                Ok(settings) => {
                    let (down, up) = commands::effective_caps(&settings);
                    let engine = lock_engine(&shared);
                    engine.backend().apply_caps(down, up);
                    w.set_down_cap(settings.down_cap_kbps.to_string().into());
                    w.set_up_cap(settings.up_cap_kbps.to_string().into());
                    w.set_alt_down_cap(settings.alt_down_cap_kbps.to_string().into());
                    w.set_alt_up_cap(settings.alt_up_cap_kbps.to_string().into());
                    push_caps_to_ui(&w, &settings);
                    let store = lock_store(&shared);
                    refresh(&w, &shared, &engine, &store);
                    true
                }
                Err(e) => {
                    w.set_status(e.message.into());
                    false
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_search(move |query| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            set_search_tag_options(&w, &store);
            run_search(&w, &store, query.as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_search_toggle_facet(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let rows: Vec<FacetRow> = w
                .get_search_facets()
                .iter()
                .map(|mut r| {
                    if r.index == index {
                        r.checked = !r.checked;
                    }
                    r
                })
                .collect();
            w.set_search_facets(ModelRc::new(Rc::new(VecModel::from(rows))));
            let store = lock_store(&shared);
            run_search(&w, &store, w.get_search_query().as_ref());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_search_tag(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            w.set_search_tag(tag);
            w.set_chip_open("".into());
            let store = lock_store(&shared);
            run_search(&w, &store, w.get_search_query().as_ref());
        });
    }

    {
        let weak = window.as_weak();
        window.on_toggle_result(move |index| {
            let Some(w) = weak.upgrade() else { return };
            let groups = w.get_result_groups();
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            if let Some(mut group) = groups.row_data(index) {
                group.open = !group.open;
                groups.set_row_data(index, group);
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_tag_filter_changed(move |tag| {
            let Some(w) = weak.upgrade() else { return };
            lock_view(&shared).tag = tag.to_string();
            recompute_jobs(&w, &shared);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_refresh_shows(move || {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            refresh_shows(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_show(move |feed_id, show, release| {
            let Some(w) = weak.upgrade() else { return };
            calendar_ui::clear_follow_context(&shared);
            open_follow_dialog(&w, &shared, feed_id, show, release, Default::default());
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_preview_changed(move |start, from| {
            let Some(w) = weak.upgrade() else { return };
            w.set_follow_start(start);
            w.set_follow_from_episode(from);
            let store = lock_store(&shared);
            refresh_follow_preview(&w, &shared, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_confirm(move |start, from| {
            let Some(w) = weak.upgrade() else { return };
            let feed_id = w.get_follow_feed_id().to_string();
            let show = w.get_follow_title().to_string();
            let release = w.get_follow_release().to_string();
            let codec = w.get_follow_codec().to_string();
            let opts = match follow_options(start.as_ref(), from.as_ref(), &codec) {
                Ok(o) => o,
                Err(e) => {
                    w.set_follow_preview_error(e.into());
                    return;
                }
            };
            let calendar = calendar_ui::follow_context(&shared);
            let store = lock_store(&shared);
            match commands::confirm_follow_with(
                &store,
                &feed_id,
                &show,
                &release,
                &opts,
                rss::now_unix(),
                &calendar
                    .as_ref()
                    .map(|p| p.extra.clone())
                    .unwrap_or_default(),
            ) {
                Ok((series_id, preview)) => {
                    if let Some(plan) = calendar.filter(|p| p.anilist_id != 0) {
                        if let Some(show) = &plan.new_show {
                            if let Err(e) = pixeltorrent::calendar::add_show(&store, show) {
                                report_cmd_error(&w, "calendar", &e);
                            }
                        }
                        if let Err(e) = pixeltorrent::calendar::link_followed(
                            &store,
                            plan.anilist_id,
                            &series_id,
                        ) {
                            report_cmd_error(&w, "calendar", &e);
                        }
                    }
                    calendar_ui::clear_follow_context(&shared);
                    w.global::<Cal>().invoke_refresh();
                    w.set_follow_open(false);
                    w.set_follow_preview_error("".into());
                    w.set_status(format!("Following {show}. {}", preview.summary()).into());
                    // Poll now so the approved releases enter the queue.
                    let _ = lock_requests(&shared)
                        .as_ref()
                        .is_some_and(|tx| tx.send(WorkerRequest::PollFeeds(None)).is_ok());
                }
                Err(e) => {
                    w.set_follow_preview_error(e.message.into());
                    return;
                }
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_follow_cancel(move || {
            let Some(w) = weak.upgrade() else { return };
            calendar_ui::clear_follow_context(&shared);
            w.set_follow_open(false);
            w.set_follow_preview_summary("".into());
            w.set_follow_preview_error("".into());
            w.set_follow_preview_rows(ModelRc::new(Rc::new(VecModel::from(
                Vec::<FollowRow>::new(),
            ))));
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_unfollow_show(move |series_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match following::unfollow(&store, series_id.as_ref()) {
                Ok(()) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_remove_followed(move |series_id| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match commands::remove_series(&store, series_id.as_ref()) {
                Ok(_) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            if let Err(e) = update_feed_panel(&w, &store) {
                report_error(&w, "feeds unreadable", e);
            }
            let _ = refresh_dl_rules(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_pick_show(move |item, show| {
            let Some(w) = weak.upgrade() else { return };
            let store = lock_store(&shared);
            match following::pick_show(&store, item.as_ref(), show.as_ref()) {
                Ok(()) => w.set_status("".into()),
                Err(e) => report_cmd_error(&w, "command failed", &e),
            }
            refresh_shows(&w, &store);
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_open_show_tags(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let id = following::show_tag_id(key.as_ref());
            refresh_tag_menu(&w, &shared, &id);
            w.set_show_tags_id(id.into());
        });
    }

    {
        let weak = window.as_weak();
        window.on_browse_follow_folder(move || {
            let Some(w) = weak.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                w.set_follow_folder(dir.to_string_lossy().into_owned().into());
            }
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_download_hit(move |link, feed_id, title| {
            let Some(w) = weak.upgrade() else { return };
            let link = link.to_string();
            // A feed download presets the matching rule's layout override;
            // search hits (empty feed id) use the global default.
            let layout = {
                let store = lock_store(&shared);
                let fallback = commands::default_layout(&store);
                if feed_id.as_str().is_empty() {
                    fallback
                } else {
                    store
                        .load_rules()
                        .unwrap_or_default()
                        .iter()
                        .find(|r| {
                            r.enabled
                                && r.applies_to(feed_id.as_str())
                                && pixeltorrent::rules::title_matches_rule(r, title.as_str())
                        })
                        .map(|r| r.layout.resolve(fallback))
                        .unwrap_or(fallback)
                }
            };
            if link.starts_with("magnet:") {
                offer_add(&shared, PendingSource::Magnet(link), Some(layout));
                return;
            }
            if !(link.starts_with("http://") || link.starts_with("https://")) {
                w.set_status("search hit is not a magnet or http(s) link".into());
                return;
            }
            // Download off the UI thread: the worker fetches the bytes and
            // opens the add window; nothing is written to a temp file.
            w.set_status("fetching torrent…".into());
            let sent = lock_requests(&shared)
                .as_ref()
                .is_some_and(|tx| tx.send(WorkerRequest::FetchHit { link, layout }).is_ok());
            if !sent {
                w.set_status("hit download failed: worker unavailable".into());
            }
        });
    }

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        std::thread::spawn(move || {
            log::info!("worker thread started");
            let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
            let mut tick: u64 = 0;
            // Generation of the staged magnet last asked about.
            let mut dialog_asked: u64 = 0;
            let mut dialog_inflight = false;
            let mut dialog_next_tick: u64 = 0;
            let mut job_tries: HashMap<String, JobTry> = HashMap::new();
            let mut last_stats_at = std::time::Instant::now();
            let mut quiet_state = QuietState::default();
            // Caps last pushed by the speed schedule (None while it is idle).
            let mut sched_applied: Option<(u32, u32)> = None;
            let mut sched_on = false;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                let mut problems: Vec<String> = Vec::new();
                let mut refreshed: Option<String> = None;

                // UI requests: download search-hit .torrent bytes off the UI thread,
                // or run a feed poll right away.
                // Poll once shortly after launch instead of waiting a full interval,
                // so a new feed or a short session still gets fetched.
                let mut poll_now = tick == 3;
                let mut answers: Option<u64> = None;
                while let Ok(request) = request_rx.try_recv() {
                    match request {
                        WorkerRequest::FetchHit { link, layout } => {
                            let http = shared.torrent_http.clone();
                            let tx = event_tx.clone();
                            std::thread::spawn(move || {
                                let result = http.fetch_bytes(&link);
                                let _ = tx.send(WorkerEvent::HitFetched {
                                    link,
                                    result,
                                    layout,
                                });
                            });
                        }
                        WorkerRequest::PollFeeds(id) => {
                            poll_now = true;
                            answers = id.or(answers);
                        }
                    }
                }

                // Background results. Locks are taken briefly, never across
                // I/O, and in the documented order.
                let mut files_ready = false;
                while let Ok(event) = event_rx.try_recv() {
                    match event {
                        WorkerEvent::DialogResolved { generation, result } => {
                            if generation == dialog_asked {
                                dialog_inflight = false;
                            }
                            // Read before the files lock: store must not be
                            // taken while a leaf lock is held.
                            let warn_risky = lock_store(&shared)
                                .load_settings()
                                .map(|s| s.quiet.warn_suspicious)
                                .unwrap_or(true);
                            let mut dlg = lock_files(&shared);
                            match add_flow::apply_resolved(
                                dlg.as_mut(),
                                generation,
                                result,
                                warn_risky,
                            ) {
                                add_flow::Resolved::Listed => files_ready = true,
                                add_flow::Resolved::GaveUp(link) => {
                                    problems.push(format!(
                                        "could not fetch file list for {link:.60}… — Add will download everything"
                                    ));
                                    files_ready = true;
                                }
                                add_flow::Resolved::Ignored => {}
                            }
                        }
                        WorkerEvent::JobResolved { id, result } => {
                            let mut give_up = None;
                            if let Some(entry) = job_tries.get_mut(&id) {
                                entry.inflight = false;
                                entry.next_tick = tick + 15;
                                match result {
                                    Ok(()) => entry.fails = 0,
                                    Err(e) => {
                                        entry.fails += 1;
                                        if entry.fails >= 8 {
                                            give_up = Some(e);
                                        }
                                    }
                                }
                            }
                            if let Some(e) = give_up {
                                log::error!("worker: metadata fetch failed for {id}: {e}");
                                lock_engine(&shared)
                                    .mark_error(&id, format!("metadata fetch failed: {e}"));
                            }
                        }
                        WorkerEvent::HitFetched {
                            link,
                            result,
                            layout,
                        } => match result {
                            Ok(bytes) => {
                                let name = commands::torrent_name_from_url(&link);
                                let shared = shared.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let source = PendingSource::Torrent { name, bytes };
                                    offer_add(&shared, source, Some(layout));
                                });
                            }
                            Err(e) => {
                                log::error!("worker: hit download failed: {e}");
                                problems.push(format!("hit download failed: {e}"));
                            }
                        },
                    }
                }
                let stat_lines = {
                    let mut engine = lock_engine(&shared);
                    engine.tick();
                    automation_ui::queue_removed(&shared, &mut engine);
                    let all_jobs = engine.jobs();
                    let save_path = lock_store(&shared)
                        .load_settings()
                        .map(|s| s.save_path)
                        .unwrap_or_default();
                    let now = std::time::Instant::now();
                    let elapsed = ((now.duration_since(last_stats_at).as_millis() as u64 + 500)
                        / 1000)
                        .min(30);
                    last_stats_at = now;
                    update_stats(&shared, &all_jobs, elapsed, &save_path)
                };
                // Automation: speed schedule, speed groups, post-completion
                // actions and the watch folder. No lock is held here; each
                // helper takes the locks it needs, briefly.
                {
                    // UI thread serializes this with form edits so neither
                    // overwrites the other's automation settings.
                    let ui_weak = weak.clone();
                    let ui_shared = shared.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = ui_weak.upgrade() {
                            automation_ui::apply_pending_groups(&ui_shared, Some(&w));
                        }
                    });
                    let auto = automation_ui::current(&shared);
                    if auto.schedule_enabled || sched_on {
                        let settings = lock_store(&shared).load_settings();
                        if let Ok(settings) = settings {
                            if auto.schedule_enabled {
                                let (weekday, minute) = automation::local_time_now();
                                let want = automation::effective_caps_at(
                                    &settings, &auto, weekday, minute,
                                );
                                // Re-assert now and then: a manual speed change
                                // in between would otherwise stick.
                                if sched_applied != Some(want) || tick.is_multiple_of(10) {
                                    shared.backend.apply_caps(want.0, want.1);
                                    sched_applied = Some(want);
                                }
                                sched_on = true;
                            } else {
                                // Turning the schedule off re-applied the base caps.
                                sched_on = false;
                                sched_applied = None;
                            }
                        }
                    }
                    {
                        let mut engine = lock_engine(&shared);
                        let running = engine.running_ids();
                        engine.apply_torrent_limits(&auto.group_limits(&running));
                    }
                    let autorun_store = lock_store(&shared).clone();
                    problems.extend(autorun::handle_completions(
                        &shared.engine,
                        &autorun_store,
                        &auto,
                    ));
                    if shared.library_backfill.swap(false, Ordering::SeqCst) {
                        problems.extend(autorun::backfill_library(&shared.engine, &autorun_store));
                    }
                    if auto.watch_enabled && tick.is_multiple_of(5) {
                        let dir = PathBuf::from(auto.watch_dir.trim());
                        for outcome in
                            autorun::scan_watch_folder(&shared.engine, &shared.store, &dir)
                        {
                            match (&outcome.added, &outcome.error) {
                                (Some(_), None) => {
                                    problems.push(format!("watch folder: added {}", outcome.file))
                                }
                                (_, Some(e)) => {
                                    problems.push(format!("watch folder: {}: {e}", outcome.file))
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if tick.is_multiple_of(30) {
                    save_stats_if_dirty(&shared);
                }
                quiet_tick(&shared, &mut quiet_state, tick);
                restart_for_vpn_when_idle(&shared);
                // Without the VPN nothing is asked for; a manual refresh says so.
                let vpn_open = shared.vpn_gate.load(Ordering::SeqCst);
                if answers.is_some() && !shared.http.is_open() {
                    problems.push("waiting for VPN".to_owned());
                }
                let poll_secs = lock_store(&shared)
                    .load_settings()
                    .map(|s| s.poll_secs)
                    .unwrap_or(300)
                    .max(1);
                if tick.is_multiple_of(60) {
                    {
                        let mut engine = lock_engine(&shared);
                        if let Err(e) = engine.save_all() {
                            problems.push(format!("periodic save: {e}"));
                        }
                    }
                    // Tracker refresh: read the URL under the store lock,
                    // fetch with no lock, then save under the store lock.
                    let now = rss::now_unix();
                    let stale = if shared.http.is_open() {
                        let store = lock_store(&shared);
                        trackers::stale_url(&store, now)
                    } else {
                        Ok(None)
                    };
                    match stale {
                        Ok(Some(url)) => {
                            let fetched = shared.http.fetch_bytes(&url);
                            let mut refreshed: Option<usize> = None;
                            {
                                let store = lock_store(&shared);
                                match fetched {
                                    Ok(raw) => {
                                        match trackers::apply_fetch_if_url(&store, &url, &raw, now)
                                        {
                                            Ok(Some(n)) => {
                                                shared.backend.set_trackers(
                                                    trackers::parse_tracker_list(&raw),
                                                );
                                                refreshed = Some(n);
                                            }
                                            Ok(None) => {}
                                            Err(e) => {
                                                match trackers::record_failure_if_url(
                                                    &store, &url, now,
                                                ) {
                                                    Ok(Some(_)) => {
                                                        problems.push(format!("trackers: {e}"))
                                                    }
                                                    Ok(None) => {}
                                                    Err(se) => problems
                                                        .push(format!("trackers: save: {se}")),
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        match trackers::record_failure_if_url(&store, &url, now) {
                                            Ok(Some(_)) => problems.push(format!("trackers: {e}")),
                                            Ok(None) => {}
                                            Err(se) => {
                                                problems.push(format!("trackers: save: {se}"))
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(n) = refreshed {
                                problems.push(format!("trackers: refreshed {n}"));
                            }
                        }
                        Ok(None) => {}
                        Err(e) => problems.push(format!("trackers: {e}")),
                    }
                }
                // Magnet metadata for the add dialog resolves with no lock
                // held. First try is immediate, then every 15s, up to 8 tries
                // (~2min); then give up and let the commit download everything.
                // A newly staged magnet is asked about at once, even while the
                // request for a cancelled one is still running.
                let want: Option<(String, u64)> = match lock_files(&shared).as_mut() {
                    Some(state) if state.fetching => match &mut state.kind {
                        FileDialogKind::NewMagnet {
                            link,
                            tries,
                            generation,
                            ..
                        } if *generation != dialog_asked
                            || (!dialog_inflight && tick >= dialog_next_tick) =>
                        {
                            *tries += 1;
                            Some((link.clone(), *generation))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                if let Some((link, generation)) = want {
                    dialog_asked = generation;
                    dialog_inflight = true;
                    dialog_next_tick = tick + 15;
                    let backend = shared.backend.clone();
                    let tx = event_tx.clone();
                    std::thread::spawn(move || {
                        let result = backend.resolve_files(&link).map_err(|e| e.to_string());
                        let _ = tx.send(WorkerEvent::DialogResolved { generation, result });
                    });
                }
                // Magnet metadata for queued jobs without a handle: resolve
                // off the engine lock so admission can attach from the
                // cached torrent bytes instead of waiting on the network.
                {
                    let queued = if vpn_open {
                        lock_engine(&shared).queued_sources()
                    } else {
                        Vec::new()
                    };
                    let queued_ids: HashSet<String> =
                        queued.iter().map(|(id, _)| id.clone()).collect();
                    job_tries.retain(|id, _| queued_ids.contains(id));
                    for (id, bytes) in queued {
                        let entry = job_tries.entry(id.clone()).or_default();
                        if entry.inflight || tick < entry.next_tick {
                            continue;
                        }
                        let Ok(Source::Magnet { link }) =
                            pixeltorrent::peersession::decode_source(&bytes)
                        else {
                            // Torrent bytes need no prefetch; admission attaches directly.
                            continue;
                        };
                        entry.inflight = true;
                        let backend = shared.backend.clone();
                        let tx = event_tx.clone();
                        std::thread::spawn(move || {
                            let result = backend
                                .resolve_files(&link)
                                .map(|_| ())
                                .map_err(|e| e.to_string());
                            let _ = tx.send(WorkerEvent::JobResolved { id, result });
                        });
                    }
                }
                // What is in `problems` from here on belongs to the poll.
                let before_poll = problems.len();
                if (poll_now || tick.is_multiple_of(poll_secs)) && shared.http.is_open() {
                    let now = rss::now_unix();
                    // Migrate legacy per-feed fields before matching, so the
                    // legacy fallback only ever sees converted feeds.
                    let (feeds, fetch_rules, rules_ok): (
                        Vec<Feed>,
                        Vec<pixeltorrent::rules::DownloadRule>,
                        bool,
                    ) = {
                        let store = lock_store(&shared);
                        if let Err(e) = commands::migrate_feed_rules(&store) {
                            problems.push(format!("rule migration failed: {}", e.message));
                        }
                        let feeds = store.load_feeds().unwrap_or_default();
                        match store.load_rules() {
                            Ok(rules) => (feeds, rules, true),
                            Err(e) => {
                                problems.push(format!("rules unreadable: {e}"));
                                (feeds, Vec::new(), false)
                            }
                        }
                    };
                    // Network phase with no lock held. A corrupt rules file
                    // fails closed: without rules no match is trustworthy,
                    // and the legacy feed fields must not decide alone.
                    let followed = lock_store(&shared).load_series().unwrap_or_default();
                    // Shows the calendar followed on their own this poll.
                    let mut auto_followed: Vec<String> = Vec::new();
                    let results = if rules_ok {
                        rss::fetch_all_following(
                            &*shared.http,
                            &feeds,
                            &fetch_rules,
                            &followed,
                            now,
                        )
                    } else {
                        Vec::new()
                    };
                    // Store phase: seen keys and search cache, plus a series
                    // snapshot for this tick.
                    let (
                        pending,
                        fetch_errors,
                        series_list,
                        snapshot,
                        failed_early_ids,
                        mut decision_log,
                        follow_only_keys,
                        scanned_ids,
                        backfill_keys,
                        live_keys,
                    ) = {
                        let store = lock_store(&shared);
                        let (mut pending, fetch_errors) =
                            rss::commit_results(&store, &feeds, results);
                        // Live feed items, remembered before queue and
                        // backfill items are added to pending.
                        let live_keys: HashSet<(String, String)> = pending
                            .iter()
                            .map(|l| (l.feed_id.clone(), l.key.clone()))
                            .collect();
                        // Before the shows are loaded, so this same poll
                        // takes what was just queued.
                        let (notices, errors) = pixeltorrent::calendar::auto_follow(&store, now);
                        auto_followed.extend(notices);
                        problems.extend(errors);
                        let mut series_list = store.load_series().unwrap_or_default();
                        let before_early = series_list.clone();
                        let mut failed_early_ids: Vec<String> = Vec::new();
                        for i in series_poll::prune_orphan_follow_queue(&mut series_list, &feeds) {
                            if let Err(e) = store.upsert_series(&series_list[i]) {
                                problems.push(format!("series queue: {e}"));
                                failed_early_ids.push(series_list[i].id.clone());
                            }
                        }
                        // Just-followed shows also take the cached releases
                        // (the followed episode and earlier ones).
                        let caches = store.load_all_entry_caches().unwrap_or_default();
                        // The backfill flag is not cleared or saved here:
                        // it clears in the locked phase for every scanned
                        // show, so a failed load under the lock loses nothing.
                        let (extra, cleared) = series_poll::backfill_links(
                            &mut series_list,
                            &feeds,
                            &caches,
                            &pending,
                        );
                        // One Follow means one scan: remember the scanned
                        // shows and the exact cache items offered.
                        let scanned_ids: Vec<String> =
                            cleared.iter().map(|&i| series_list[i].id.clone()).collect();
                        let backfill_keys: HashSet<(String, String, String, String)> = extra
                            .iter()
                            .map(|it| {
                                (
                                    it.feed_id.clone(),
                                    it.key.clone(),
                                    it.link.clone(),
                                    it.title.clone(),
                                )
                            })
                            .collect();
                        // Two values: the baseline snapshot is what is
                        // really on disk after the early saves, while
                        // `series_list` (the working copy) keeps the queue
                        // and backfill changes; the final merge then retries
                        // whatever the early save did not write, this poll.
                        // Work existing purely because of Follow (queue and
                        // backfill items), for the unowned-item decision.
                        let mut follow_only_keys: HashSet<(String, String)> = HashSet::new();
                        for s in &before_early {
                            for p in &s.follow_queue {
                                follow_only_keys.insert((p.feed_id.clone(), p.key.clone()));
                            }
                        }
                        for it in &extra {
                            follow_only_keys.insert((it.feed_id.clone(), it.key.clone()));
                        }
                        let snapshot = series_poll::reload_poll_snapshot(&store, before_early);
                        pending.extend(extra);
                        pending.extend(series_poll::follow_queue_links(&series_list, &feeds));
                        let mut seen = HashSet::new();
                        pending.retain(|l| seen.insert((l.feed_id.clone(), l.key.clone())));
                        let mut decision_log = store.load_decisions().unwrap_or_default();
                        decision_log.retain_cached(&caches);
                        // History is not loaded here: poll changes are applied
                        // onto the latest stored history at the final write, so
                        // an unreadable file errors there instead of being
                        // silently replaced by an empty snapshot.
                        // The snapshot lets the save below tell user profile
                        // edits made during the poll from poll changes.
                        (
                            pending,
                            fetch_errors,
                            series_list,
                            snapshot,
                            failed_early_ids,
                            decision_log,
                            follow_only_keys,
                            scanned_ids,
                            backfill_keys,
                            live_keys,
                        )
                    };
                    for text in auto_followed {
                        tray_notify(&shared, "Following from your calendar", &text, false);
                        post_status(&shared, text);
                    }
                    let failed_feeds: HashSet<&str> =
                        fetch_errors.iter().map(|(id, _)| id.as_str()).collect();
                    if rules_ok {
                        refreshed = Some(commands::refresh_result(feeds.len(), failed_feeds.len()));
                    }
                    for (feed_id, e) in fetch_errors {
                        problems.push(format!("feed {feed_id}: {e}"));
                    }
                    let mut ready: Vec<(&NewLink, Option<Vec<u8>>)> = Vec::new();
                    let mut failed: Vec<(String, String)> = Vec::new();
                    // Not fetched because the VPN is away: no failed attempt.
                    let mut gated: Vec<&NewLink> = Vec::new();
                    let mut poll_records: Vec<DecisionRecord> = Vec::new();
                    let record_now = now;
                    let mut push_record =
                        |item: &NewLink,
                         outcome: &str,
                         action: &str,
                         reason: &str,
                         explanation: String,
                         series: Option<(&str, &str)>,
                         winner: Option<&str>| {
                            poll_records.push(DecisionRecord {
                                feed_id: item.feed_id.clone(),
                                key: item.key.clone(),
                                title: item.title.clone(),
                                outcome: outcome.to_owned(),
                                action: action.to_owned(),
                                reason: reason.to_owned(),
                                explanation,
                                series_id: series.map(|s| s.0.to_owned()),
                                series_title: series.map(|s| s.1.to_owned()),
                                winner_title: winner.map(str::to_owned),
                                decided_at: record_now,
                            });
                        };
                    for item in &pending {
                        if item.link.starts_with("magnet:") {
                            ready.push((item, None));
                        } else {
                            match shared.torrent_http.fetch_torrent_unless_gated(&item.link) {
                                None => {
                                    // Unstaged below, so a later poll takes it.
                                    gated.push(item);
                                    failed.push((item.feed_id.clone(), item.key.clone()));
                                }
                                Some(Ok(bytes)) => ready.push((item, Some(bytes))),
                                Some(Err(e)) => {
                                    problems.push(format!("feed {}: {}", item.feed_id, e.message));
                                    failed.push((item.feed_id.clone(), item.key.clone()));
                                    push_record(
                                        item,
                                        "failed",
                                        "error",
                                        "torrent-fetch-failed",
                                        decisions::explain_reason(
                                            "torrent-fetch-failed",
                                            &item.title,
                                            None,
                                            None,
                                        ),
                                        None,
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    // Prefetch torrent bytes for expired holds (snapshot for
                    // fetch only; revalidated against the working copy below).
                    let mut hold_bytes: HashMap<String, Vec<u8>> = HashMap::new();
                    let mut hold_links: Vec<String> = Vec::new();
                    let expired_holds = series_poll::expired_hold_plans(&series_list, now);
                    for hp in &expired_holds {
                        if !hp.link.starts_with("magnet:") && !hold_bytes.contains_key(&hp.link) {
                            hold_links.push(hp.link.clone());
                        }
                    }
                    for link in &hold_links {
                        match shared.torrent_http.fetch_torrent_unless_gated(link) {
                            None => {}
                            Some(Ok(bytes)) => {
                                hold_bytes.insert(link.clone(), bytes);
                            }
                            Some(Err(e)) => problems.push(format!("series hold: {}", e.message)),
                        }
                    }
                    // Prefetch torrent bytes for explicit requests (snapshot
                    // for fetch only; re-decided under the lock below).
                    let mut explicit_bytes: HashMap<String, Vec<u8>> = HashMap::new();
                    let mut explicit_failed_links: HashMap<String, bool> = HashMap::new();
                    let mut explicit_links: Vec<String> = Vec::new();
                    let early_jobs = {
                        let engine = lock_engine(&shared);
                        jobs_snapshot(&engine)
                    };
                    let early_records: Vec<pixeltorrent::history::EpisodeRecord> = {
                        let store = lock_store(&shared);
                        match store.episode_history_entry() {
                            pixeltorrent::store::EpisodeHistoryEntry::Loaded(h) => h.records,
                            _ => Vec::new(),
                        }
                    };
                    for s in &series_list {
                        for r in &s.explicit_requests {
                            if matches!(r.state, pixeltorrent::series::ExplicitState::Queued)
                                && !r.link.starts_with("magnet:")
                                && (r.failed_job_id.is_empty()
                                    || pixeltorrent::missing::saved_job_action(
                                        &r.failed_job_id,
                                        &early_jobs,
                                    ) == pixeltorrent::missing::SavedJobAction::Readd)
                                && !matches!(
                                    pixeltorrent::missing::episode_coverage(
                                        s,
                                        &early_records,
                                        &early_jobs,
                                        &r.episode_key,
                                    ),
                                    pixeltorrent::missing::EpisodeCoverage::Downloaded
                                        | pixeltorrent::missing::EpisodeCoverage::InProgress
                                )
                                && !explicit_links.contains(&r.link)
                            {
                                explicit_links.push(r.link.clone());
                            }
                        }
                    }
                    for link in &explicit_links {
                        match shared.torrent_http.fetch_torrent_unless_gated(link) {
                            // Neither fetched nor failed: the request waits.
                            None => {}
                            Some(Ok(bytes)) => {
                                explicit_bytes.insert(link.clone(), bytes);
                            }
                            Some(Err(e)) => {
                                problems.push(format!("series explicit download: {}", e.message));
                                explicit_failed_links.insert(link.clone(), e.is_permanent());
                            }
                        }
                    }
                    // Best release of an episode first, so it is the one taken.
                    ready.sort_by_key(|(item, _)| {
                        std::cmp::Reverse(following::release_rank(&item.title))
                    });
                    let has_explicit = series_poll::requests_pending_phase(&series_list);
                    let ready_or_holds = !ready.is_empty()
                        || !expired_holds.is_empty()
                        || has_explicit
                        || snapshot.iter().any(|s| s.backfill);
                    let enter_final = ready_or_holds
                        || !series_poll::final_save_ids(&failed_early_ids, &[], ready_or_holds)
                            .is_empty();
                    if enter_final {
                        let mut engine = lock_engine(&shared);
                        let store = lock_store(&shared);
                        let settings = store.load_settings().unwrap_or_default();
                        let default_layout = settings.ui.layout();
                        let start_paused = settings.start_paused;
                        let fire_rule =
                            |rules: &mut Vec<DownloadRule>,
                             fired: &mut HashSet<String>,
                             matched: Option<&DownloadRule>,
                             problems: &mut Vec<String>| {
                                let Some(r) = matched else { return };
                                if !pixeltorrent::rules::mark_rule_fired(rules, fired, &r.id, now) {
                                    return;
                                }
                                match store.load_rules() {
                                    Ok(mut all) => {
                                        if let Some(rr) = all.iter_mut().find(|x| x.id == r.id) {
                                            rr.last_matched_at = Some(now);
                                            if let Err(e) = store.upsert_rule(rr) {
                                                problems.push(format!("rule save: {e}"));
                                            }
                                        }
                                    }
                                    Err(e) => problems.push(format!("rule save: {e}")),
                                }
                            };
                        // One version from here on: freshly loaded feeds, rules and shows,
                        // with only this poll's failed early saves
                        // reapplied. The locks stay held until after the
                        // final save, so nothing changes underneath.
                        let current = series_poll::reload_current(
                            &store,
                            &snapshot,
                            &series_list,
                            &failed_early_ids,
                            rules_ok,
                        );
                        if let Err(e) = &current {
                            problems.push(format!("feeds, rules and shows: {e}"));
                            for item in &pending {
                                failed.push((item.feed_id.clone(), item.key.clone()));
                            }
                        }
                        if let Ok(current) = current {
                            let fetch_feeds = &feeds;
                            ready.retain(|(item, _)| current.has_feed(&item.feed_id));
                            let series_poll::Current {
                                feeds,
                                mut rules,
                                mut working,
                                early_changed,
                            } = current;
                            let mut poll_history_records: Vec<
                                pixeltorrent::history::EpisodeRecord,
                            > = Vec::new();
                            let mut poll_history_notes: Vec<pixeltorrent::history::HistoryNote> =
                                Vec::new();
                            let mut dirty: HashSet<usize> = HashSet::new();
                            // One Follow means one scan: clear the flag on
                            // the freshly loaded shows before any intake.
                            for idx in series_poll::clear_scanned_backfill(
                                &mut working,
                                &snapshot,
                                &scanned_ids,
                            ) {
                                dirty.insert(idx);
                            }
                            // Their one scan is used up: keep followed
                            // releases that could not be fetched queued.
                            for item in &gated {
                                let backfill = backfill_keys.contains(&(
                                    item.feed_id.clone(),
                                    item.key.clone(),
                                    item.link.clone(),
                                    item.title.clone(),
                                )) && !live_keys
                                    .contains(&(item.feed_id.clone(), item.key.clone()));
                                if !backfill {
                                    continue;
                                }
                                if let Some(plan) =
                                    series_poll::plan_for_item(&working, &feeds, item, now)
                                {
                                    if series_poll::queue_held_back_item(
                                        &mut working[plan.series_index],
                                        item,
                                    ) {
                                        dirty.insert(plan.series_index);
                                    }
                                }
                            }
                            let mut fired_rules: HashSet<String> = HashSet::new();
                            let mut handled: HashSet<(String, String)> = HashSet::new();
                            // Explicit requests first, with their stored links,
                            // so a better automatic release in this same poll
                            // cannot take a chosen episode's place. All request
                            // decisions live in
                            // series_poll::process_explicit_requests; the worker
                            // only adds through the intake and maps the outcome
                            // onto history records and decision records.
                            let mut processed_requests: HashSet<(String, String, String, String)> =
                                HashSet::new();
                            let mut explicit_covered: HashSet<(String, String)> = HashSet::new();
                            let mut waiting_keys: HashSet<(String, String)> = HashSet::new();

                            {
                                let jobs_now = jobs_snapshot(&engine);
                                dirty.extend(pixeltorrent::missing::drop_unneeded_batches(
                                    &store,
                                    &mut working,
                                    &jobs_now,
                                ));
                                let history_records: Vec<pixeltorrent::history::EpisodeRecord> =
                                    match store.episode_history_entry() {
                                        pixeltorrent::store::EpisodeHistoryEntry::Loaded(h) => {
                                            h.records
                                        }
                                        _ => Vec::new(),
                                    };
                                let mut add_explicit = |series: &pixeltorrent::series::Series,
                                                    req: &pixeltorrent::series::ExplicitRequest,
                                                    bytes: Option<&[u8]>|
                             -> Result<series_poll::AddedJob, String> {
                                let dir = commands::resolve_save_dir(
                                    &settings,
                                    if series.folder.trim().is_empty() {
                                        None
                                    } else {
                                        Some(series.folder.as_str())
                                    },
                                );
                                // A request left Failed with a job resumes
                                // that same torrent first; only a gone job
                                // falls through to adding the link again.
                                // A saved job in Error resumes first (no
                                // fetch, no re-add); any resume error fails
                                // the request with that reason, keeping the
                                // job id. Gone jobs fall through to the link.
                                if pixeltorrent::missing::saved_job_action(
                                    &req.failed_job_id,
                                    &jobs_now,
                                ) == pixeltorrent::missing::SavedJobAction::Resume
                                {
                                    // Resume, then read the job again: a job
                                    // straight back in Error is a failure.
                                    let resume_result = commands::resume_job(
                                        &mut engine,
                                        &req.failed_job_id,
                                    )
                                    .map_err(|e| e.message);
                                    let after = jobs_snapshot(&engine);
                                    return Ok(series_poll::AddedJob {
                                        job_id: req.failed_job_id.clone(),
                                        immediate_error: pixeltorrent::missing::resume_immediate_error(
                                            resume_result,
                                            after.iter().find(|j| j.id == req.failed_job_id),
                                        ),
                                    });
                                }
                                let out = match bytes {
                                    None => apply_magnet(
                                        &mut engine,
                                        &req.link,
                                        &dir,
                                        default_layout,
                                        start_paused,
                                    ),
                                    Some(b) => apply_torrent_bytes(
                                        &mut engine,
                                        b,
                                        &dir,
                                        default_layout,
                                        start_paused,
                                    ),
                                };
                                out.map(|id| {
                                    let immediate_error = engine
                                        .jobs()
                                        .iter()
                                        .find(|j| {
                                            j.id == id
                                                && j.state == pixeltorrent::engine::JobState::Error
                                        })
                                        .and_then(|j| j.error.clone());
                                    series_poll::AddedJob {
                                        job_id: id,
                                        immediate_error,
                                    }
                                })
                            };
                                let outcome = series_poll::process_explicit_requests(
                                    &mut working,
                                    &explicit_bytes,
                                    &explicit_failed_links,
                                    &history_records,
                                    &jobs_now,
                                    now,
                                    &mut add_explicit,
                                );
                                processed_requests.extend(outcome.consumed.iter().cloned());
                                dirty.extend(outcome.dirty.iter().copied());
                                for added in &outcome.added {
                                    let idx = added.series_index;
                                    explicit_covered.extend(
                                        added
                                            .decision
                                            .keys
                                            .iter()
                                            .map(|k| (working[idx].id.clone(), k.clone())),
                                    );
                                    if let Some(rec) =
                                        pixeltorrent::history::EpisodeRecord::from_match(
                                            &working[idx],
                                            &added.decision,
                                            &added.job_id,
                                            &added.title,
                                            now,
                                        )
                                    {
                                        poll_history_records.push(rec);
                                    }
                                    {
                                        let (loc, files, completed_at) =
                                            history_snapshot(&engine, &added.job_id);
                                        poll_history_notes.push(
                                            pixeltorrent::history::HistoryNote {
                                                job_id: added.job_id.clone(),
                                                location: loc,
                                                files,
                                                completed_at,
                                            },
                                        );
                                    }
                                    let view = NewLink {
                                        feed_id: added.feed_id.clone(),
                                        link: added.link.clone(),
                                        title: added.title.clone(),
                                        key: added.link.clone(),
                                        time: 0,
                                    };
                                    push_record(
                                        &view,
                                        "download",
                                        decisions::action_label(added.decision.action),
                                        &added.decision.reason,
                                        decisions::explain_reason(
                                            &added.decision.reason,
                                            &added.title,
                                            None,
                                            Some(&working[idx].title),
                                        ),
                                        Some((&working[idx].id, &working[idx].title)),
                                        None,
                                    );
                                    if let Err(e) = commands::copy_show_tags(
                                        &store,
                                        &working[idx].title,
                                        &added.job_id,
                                    ) {
                                        problems.push(e.message);
                                    } else if let Ok(tags) = store.load_tags() {
                                        *lock_tags(&shared) = tags;
                                    }
                                }
                                for failed in &outcome.failed {
                                    let idx = failed.series_index;
                                    let view = NewLink {
                                        feed_id: failed.feed_id.clone(),
                                        link: failed.link.clone(),
                                        title: failed.title.clone(),
                                        key: failed.link.clone(),
                                        time: 0,
                                    };
                                    problems.push(format!(
                                        "series {}: {}",
                                        working[idx].title, failed.reason_text
                                    ));
                                    push_record(
                                        &view,
                                        "failed",
                                        "error",
                                        &failed.reason_code,
                                        failed.reason_text.clone(),
                                        Some((&working[idx].id, &working[idx].title)),
                                        None,
                                    );
                                }
                                explicit_covered.extend(outcome.deferred.iter().cloned());
                                waiting_keys.extend(outcome.deferred.iter().cloned());
                                // Still-queued requests also hold back automatic
                                // releases covering their episodes this poll.
                                for s in &working {
                                    for r in &s.explicit_requests {
                                        if r.state == pixeltorrent::series::ExplicitState::Queued {
                                            waiting_keys
                                                .insert((s.id.clone(), r.episode_key.clone()));
                                        }
                                    }
                                }
                            }
                            for (item, bytes) in &ready {
                                let matched = pixeltorrent::rules::matching_rule_available(
                                    &rules,
                                    &item.feed_id,
                                    &item.title,
                                    now,
                                    &fired_rules,
                                )
                                .cloned();
                                let Some(mut plan) =
                                    series_poll::plan_for_item(&working, &feeds, item, now)
                                else {
                                    // A show removed, paused, or out of
                                    // scope during the fetch: rules still
                                    // apply as for any unowned item; only
                                    // Follow-only work without a rule
                                    // drops, and a live item is left unseen.
                                    match series_poll::unowned_action_for(
                                        &followed,
                                        fetch_feeds,
                                        item,
                                        &live_keys,
                                        &follow_only_keys,
                                        matched.is_some(),
                                    ) {
                                        series_poll::UnownedAction::DropHandled => {
                                            handled
                                                .insert((item.feed_id.clone(), item.key.clone()));
                                            push_record(
                                                item,
                                                "not-followed",
                                                "ignore",
                                                "no-rule",
                                                decisions::explain_reason(
                                                    "no-rule",
                                                    &item.title,
                                                    None,
                                                    None,
                                                ),
                                                None,
                                                None,
                                            );
                                            continue;
                                        }
                                        series_poll::UnownedAction::DropUnstaged => {
                                            failed.push((item.feed_id.clone(), item.key.clone()));
                                            push_record(
                                                item,
                                                "skipped",
                                                "ignore",
                                                "no-rule",
                                                decisions::explain_reason(
                                                    "no-rule",
                                                    &item.title,
                                                    None,
                                                    None,
                                                ),
                                                None,
                                                None,
                                            );
                                            continue;
                                        }
                                        series_poll::UnownedAction::LegacyRules => {}
                                    }
                                    // No owning series: rule-filtered path. The
                                    // matched rule's dir/layout wins over global.
                                    if matched.is_none() {
                                        use pixeltorrent::rules::Unmatched;
                                        let why = pixeltorrent::rules::why_unmatched(
                                            &fetch_rules,
                                            &rules,
                                            &item.feed_id,
                                            &item.title,
                                            now,
                                        );
                                        let (outcome, reason) = match why {
                                            Unmatched::Cooldown => ("skipped", "rule-cooldown"),
                                            Unmatched::RuleChanged => ("skipped", "no-rule"),
                                            Unmatched::NoRule => ("not-followed", "no-rule"),
                                        };
                                        if why == Unmatched::NoRule {
                                            handled
                                                .insert((item.feed_id.clone(), item.key.clone()));
                                        } else {
                                            // Unstage so a later poll can take it.
                                            failed.push((item.feed_id.clone(), item.key.clone()));
                                        }
                                        push_record(
                                            item,
                                            outcome,
                                            "ignore",
                                            reason,
                                            decisions::explain_reason(
                                                reason,
                                                &item.title,
                                                None,
                                                None,
                                            ),
                                            None,
                                            None,
                                        );
                                        continue;
                                    }
                                    let dir = commands::rule_save_dir(&settings, matched.as_ref());
                                    let layout = matched
                                        .as_ref()
                                        .map(|r| r.layout.resolve(default_layout))
                                        .unwrap_or(default_layout);
                                    let out = match bytes {
                                        None => apply_magnet(
                                            &mut engine,
                                            &item.link,
                                            &dir,
                                            layout,
                                            start_paused,
                                        ),
                                        Some(b) => apply_torrent_bytes(
                                            &mut engine,
                                            b,
                                            &dir,
                                            layout,
                                            start_paused,
                                        ),
                                    };
                                    match out {
                                        Ok(_) => {
                                            handled
                                                .insert((item.feed_id.clone(), item.key.clone()));
                                            push_record(
                                                item,
                                                "rule",
                                                "add",
                                                "rule",
                                                decisions::explain_reason(
                                                    "rule",
                                                    &item.title,
                                                    None,
                                                    None,
                                                ),
                                                None,
                                                None,
                                            );
                                            // Cooldown bookkeeping: later items
                                            // this poll and the next poll skip it.
                                            fire_rule(
                                                &mut rules,
                                                &mut fired_rules,
                                                matched.as_ref(),
                                                &mut problems,
                                            );
                                        }
                                        Err(e) => {
                                            problems.push(format!("feed {}: {}", item.feed_id, e));
                                            failed.push((item.feed_id.clone(), item.key.clone()));
                                            push_record(
                                                item,
                                                "failed",
                                                "error",
                                                "add-failed",
                                                format!("Could not add this release: {e}"),
                                                None,
                                                None,
                                            );
                                        }
                                    }
                                    continue;
                                };
                                // A release covering any episode with a waiting
                                // explicit request is held back unconsumed.
                                if series_poll::release_covers_waiting(
                                    &plan.decision.parsed,
                                    &plan.series_id,
                                    &waiting_keys,
                                ) {
                                    // A held-back backfill item is queued
                                    // exact for the next poll; live feed
                                    // items just come again when unstaged.
                                    // A live item is never queued as
                                    // Follow-only work, even when a cache
                                    // copy shares its exact identity.
                                    let is_backfill_item = backfill_keys.contains(&(
                                        item.feed_id.clone(),
                                        item.key.clone(),
                                        item.link.clone(),
                                        item.title.clone(),
                                    )) && !live_keys
                                        .contains(&(item.feed_id.clone(), item.key.clone()));
                                    if is_backfill_item
                                        && series_poll::queue_held_back_item(
                                            &mut working[plan.series_index],
                                            item,
                                        )
                                    {
                                        dirty.insert(plan.series_index);
                                    }
                                    failed.push((item.feed_id.clone(), item.key.clone()));
                                    push_record(
                                        item,
                                        "waiting",
                                        "ignore",
                                        "waiting-request",
                                        decisions::explain_reason(
                                            "waiting-request",
                                            &item.title,
                                            None,
                                            Some(&plan.series_title),
                                        ),
                                        Some((&plan.series_id, &plan.series_title)),
                                        None,
                                    );
                                    continue;
                                }
                                // An explicit choice made earlier in this poll
                                // wins over even a better automatic release.
                                if series_poll::decision_covered_by(
                                    &plan.decision,
                                    &plan.series_id,
                                    &explicit_covered,
                                ) {
                                    plan.decision.action = JobAction::Ignore;
                                    plan.decision.reason = "duplicate".to_owned();
                                }
                                let idx = plan.series_index;
                                let winner_title = plan
                                    .decision
                                    .keys
                                    .iter()
                                    .find_map(|k| working[idx].episodes.get(k))
                                    .map(|st| st.title.clone())
                                    .filter(|t| t != &item.title);
                                match plan.decision.action {
                                    // Owned but waiting: record provisionally, no
                                    // download. The feed key stays staged.
                                    JobAction::Hold => {
                                        record_episode(
                                            &mut working[idx],
                                            &plan.decision,
                                            "",
                                            &item.title,
                                            &item.link,
                                            now,
                                        );
                                        dirty.insert(idx);
                                        handled.insert((item.feed_id.clone(), item.key.clone()));
                                        let reason = plan.decision.reason.clone();
                                        push_record(
                                            item,
                                            "waiting",
                                            "hold",
                                            &reason,
                                            decisions::explain_reason(
                                                &reason,
                                                &item.title,
                                                None,
                                                Some(&plan.series_title),
                                            ),
                                            Some((&plan.series_id, &plan.series_title)),
                                            None,
                                        );
                                    }
                                    // Owned and rejected: stay staged, no download.
                                    JobAction::Ignore => {
                                        handled.insert((item.feed_id.clone(), item.key.clone()));
                                        let reason = plan.decision.reason.clone();
                                        push_record(
                                            item,
                                            "skipped",
                                            "ignore",
                                            &reason,
                                            decisions::explain_reason(
                                                &reason,
                                                &item.title,
                                                winner_title.as_deref(),
                                                Some(&plan.series_title),
                                            ),
                                            Some((&plan.series_id, &plan.series_title)),
                                            winner_title.as_deref(),
                                        );
                                    }
                                    JobAction::Add | JobAction::Upgrade => {
                                        // Series folder wins over the matched
                                        // rule's dir; empty falls back as usual.
                                        let folder = if plan.folder.trim().is_empty() {
                                            matched.as_ref().map(|r| r.rule_dir.clone())
                                        } else {
                                            Some(plan.folder.clone())
                                        };
                                        let dir = commands::resolve_save_dir(
                                            &settings,
                                            folder.as_deref(),
                                        );
                                        let out = match bytes {
                                            None => apply_magnet(
                                                &mut engine,
                                                &item.link,
                                                &dir,
                                                default_layout,
                                                start_paused,
                                            ),
                                            Some(b) => apply_torrent_bytes(
                                                &mut engine,
                                                b,
                                                &dir,
                                                default_layout,
                                                start_paused,
                                            ),
                                        };
                                        match out {
                                            Ok(id) => {
                                                let action =
                                                    decisions::action_label(plan.decision.action);
                                                let reason = plan.decision.reason.clone();
                                                record_episode(
                                                    &mut working[idx],
                                                    &plan.decision,
                                                    &id,
                                                    &item.title,
                                                    &item.link,
                                                    now,
                                                );
                                                if let Some(rec) =
                                                    pixeltorrent::history::EpisodeRecord::from_match(
                                                        &working[idx],
                                                        &plan.decision,
                                                        &id,
                                                        &item.title,
                                                        now,
                                                    )
                                                {
                                                    poll_history_records.push(rec);
                                                }
                                                {
                                                    let (loc, files, completed_at) =
                                                        history_snapshot(&engine, &id);
                                                    poll_history_notes.push(
                                                        pixeltorrent::history::HistoryNote {
                                                            job_id: id.clone(),
                                                            location: loc,
                                                            files,
                                                            completed_at,
                                                        },
                                                    );
                                                }
                                                dirty.insert(idx);
                                                handled.insert((
                                                    item.feed_id.clone(),
                                                    item.key.clone(),
                                                ));
                                                push_record(
                                                    item,
                                                    "download",
                                                    action,
                                                    &reason,
                                                    decisions::explain_reason(
                                                        &reason,
                                                        &item.title,
                                                        None,
                                                        Some(&plan.series_title),
                                                    ),
                                                    Some((&plan.series_id, &plan.series_title)),
                                                    None,
                                                );
                                                fire_rule(
                                                    &mut rules,
                                                    &mut fired_rules,
                                                    matched.as_ref(),
                                                    &mut problems,
                                                );
                                                if let Err(e) = commands::copy_show_tags(
                                                    &store,
                                                    &plan.series_title,
                                                    &id,
                                                ) {
                                                    problems.push(e.message);
                                                } else if let Ok(tags) = store.load_tags() {
                                                    *lock_tags(&shared) = tags;
                                                }
                                            }
                                            Err(e) => {
                                                problems.push(format!(
                                                    "series {}: {}",
                                                    plan.series_title, e
                                                ));
                                                failed
                                                    .push((item.feed_id.clone(), item.key.clone()));
                                                push_record(
                                                    item,
                                                    "failed",
                                                    "error",
                                                    "add-failed",
                                                    format!("Could not add this release: {e}"),
                                                    Some((&plan.series_id, &plan.series_title)),
                                                    None,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            // Expired holds download even with no fresh feed item.
                            // Recomputed against the working copy so items handled
                            // above win over the stored held link.
                            for hp in series_poll::expired_hold_plans(&working, now) {
                                // A waiting explicit request holds back holds too.
                                if series_poll::release_covers_waiting(
                                    &hp.decision.parsed,
                                    &working[hp.series_index].id,
                                    &waiting_keys,
                                ) || series_poll::decision_covered_by(
                                    &hp.decision,
                                    &working[hp.series_index].id,
                                    &explicit_covered,
                                ) {
                                    continue;
                                }
                                if hp.link.starts_with("magnet:") {
                                    match apply_magnet(
                                        &mut engine,
                                        &hp.link,
                                        &commands::resolve_save_dir(
                                            &settings,
                                            if hp.folder.trim().is_empty() {
                                                None
                                            } else {
                                                Some(hp.folder.as_str())
                                            },
                                        ),
                                        default_layout,
                                        start_paused,
                                    ) {
                                        Ok(id) => {
                                            series_poll::complete_hold_download(
                                                &mut working[hp.series_index],
                                                &hp.decision,
                                                &id,
                                                &hp.title,
                                                &hp.link,
                                                now,
                                            );
                                            if let Some(rec) =
                                                pixeltorrent::history::EpisodeRecord::from_match(
                                                    &working[hp.series_index],
                                                    &hp.decision,
                                                    &id,
                                                    &hp.title,
                                                    now,
                                                )
                                            {
                                                poll_history_records.push(rec);
                                            }
                                            {
                                                let (loc, files, completed_at) =
                                                    history_snapshot(&engine, &id);
                                                poll_history_notes.push(
                                                    pixeltorrent::history::HistoryNote {
                                                        job_id: id.clone(),
                                                        location: loc,
                                                        files,
                                                        completed_at,
                                                    },
                                                );
                                            }
                                            dirty.insert(hp.series_index);
                                        }
                                        Err(e) => problems
                                            .push(format!("series {}: {e}", hp.series_title)),
                                    }
                                    continue;
                                }
                                let Some(bytes) = hold_bytes.get(&hp.link) else {
                                    // Fetch already failed (or the hold is new this
                                    // tick): the state is untouched, retry next tick.
                                    continue;
                                };
                                // Series folder wins; empty falls back to global.
                                let dir = commands::resolve_save_dir(
                                    &settings,
                                    if hp.folder.trim().is_empty() {
                                        None
                                    } else {
                                        Some(hp.folder.as_str())
                                    },
                                );
                                match apply_torrent_bytes(
                                    &mut engine,
                                    bytes,
                                    &dir,
                                    default_layout,
                                    start_paused,
                                ) {
                                    Ok(id) => {
                                        series_poll::complete_hold_download(
                                            &mut working[hp.series_index],
                                            &hp.decision,
                                            &id,
                                            &hp.title,
                                            &hp.link,
                                            now,
                                        );
                                        if let Some(rec) =
                                            pixeltorrent::history::EpisodeRecord::from_match(
                                                &working[hp.series_index],
                                                &hp.decision,
                                                &id,
                                                &hp.title,
                                                now,
                                            )
                                        {
                                            poll_history_records.push(rec);
                                        }
                                        {
                                            let (loc, files, completed_at) =
                                                history_snapshot(&engine, &id);
                                            poll_history_notes.push(
                                                pixeltorrent::history::HistoryNote {
                                                    job_id: id.clone(),
                                                    location: loc,
                                                    files,
                                                    completed_at,
                                                },
                                            );
                                        }
                                        dirty.insert(hp.series_index);
                                    }
                                    Err(e) => {
                                        problems.push(format!("series {}: {e}", hp.series_title));
                                    }
                                }
                            }
                            // Consume approved Follow selections once handled,
                            // exact entries only; failures (and replacements
                            // made during the fetch) stay queued.
                            let handled_exact: HashSet<(String, String, String, String)> = ready
                                .iter()
                                .filter(|(item, _)| {
                                    handled.contains(&(item.feed_id.clone(), item.key.clone()))
                                })
                                .map(|(item, _)| {
                                    (
                                        item.feed_id.clone(),
                                        item.key.clone(),
                                        item.link.clone(),
                                        item.title.clone(),
                                    )
                                })
                                .collect();
                            for idx in
                                series_poll::clear_follow_queue_exact(&mut working, &handled_exact)
                            {
                                dirty.insert(idx);
                            }
                            // Save every changed show as it is, plus the shows
                            // whose failed early saves were reapplied at the
                            // start of this phase. No second load, no merge.
                            dirty.extend(early_changed.iter().copied());
                            let save_idx: Vec<usize> = dirty.iter().copied().collect();
                            problems
                                .extend(series_poll::save_poll_shows(&store, &working, &save_idx));
                            // Apply only this poll's own records and notes onto
                            // the latest stored history (no seeding from the
                            // poll-start snapshot, which a restore during the
                            // fetch may have replaced). An unreadable history
                            // reports a problem but never stops the downloads.
                            if let Err(e) = commands::apply_poll_episode_history(
                                &store,
                                &poll_history_records,
                                &poll_history_notes,
                            ) {
                                problems.push(format!("episode history: {}", e.message));
                            }
                        } // end of the successful-load phase
                    }
                    if !poll_records.is_empty() {
                        for record in poll_records {
                            decision_log.put(record);
                        }
                        let store = lock_store(&shared);
                        if let Err(e) = store.save_decisions(&decision_log) {
                            problems.push(format!("decisions: save: {e}"));
                        }
                    }
                    if !failed.is_empty() {
                        let store = lock_store(&shared);
                        for (feed_id, key) in &failed {
                            if let Err(e) = rss::unstage_key(&store, feed_id, key) {
                                problems.push(format!("feed {feed_id}: save: {e}"));
                            }
                        }
                    }
                    // Push fresh cached entries and rule matches to the Feeds tab.
                    let weak = weak.clone();
                    let shared = shared.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if shared.is_locked() {
                            return;
                        }
                        if let Some(w) = weak.upgrade() {
                            let engine = lock_engine(&shared);
                            let store = lock_store(&shared);
                            refresh(&w, &shared, &engine, &store);
                            drop(store);
                            drop(engine);
                            w.global::<Cal>().invoke_refresh();
                            // The poll may have changed the selected show's
                            // missing count (downloads, failures).
                            let selected = w.get_dl_selected_id().to_string();
                            if let Some(sid) = selected.strip_prefix(DL_SERIES_PREFIX) {
                                spawn_missing_count(weak.clone(), shared.clone(), sid.to_owned());
                                // An open dialog for that show refreshes too.
                                if w.get_episode_history_open()
                                    && w.get_episode_history_series_id().as_str() == sid
                                {
                                    spawn_episode_dialog(
                                        weak.clone(),
                                        shared.clone(),
                                        sid.to_owned(),
                                        false,
                                    );
                                }
                            }
                        }
                    });
                }
                for problem in &problems {
                    log_worker_notice(problem);
                }
                let poll_errors = problems.split_off(before_poll);
                // Taken last: the network work above can take seconds.
                let (mut rows, paused, summary, counts, tray_tip, all_paused, detail) = {
                    let engine = lock_engine(&shared);
                    let all_jobs = engine.jobs();
                    let reduced = lock_store(&shared)
                        .load_settings()
                        .is_ok_and(|s| s.speed_reduced);
                    let view = view_snapshot(&shared);
                    let filtered = commands::query_jobs(
                        &all_jobs,
                        &view.filter,
                        StatusFilter::from_key(&view.prefs.status_filter),
                        SortField::from_key(&view.prefs.sort_by),
                        view.prefs.sort_desc,
                    );
                    let tags = lock_tags(&shared).clone();
                    let filtered = commands::jobs_with_tag(filtered, &tags, &view.tag);
                    let paused: Vec<bool> = filtered
                        .iter()
                        .map(|j| j.state == JobState::Paused)
                        .collect();
                    // Details for the selected id only: peer snapshots stay bounded.
                    let detail = lock_selected(&shared).detail.clone();
                    let detail =
                        detail.and_then(|id| Some((detail_view(&engine, &tags, &id)?, id)));
                    (
                        job_rows(&filtered, &tags, &[]),
                        paused,
                        summary_text(&all_jobs, reduced),
                        commands::status_counts(&all_jobs),
                        commands::tray_tooltip(&all_jobs),
                        commands::all_jobs_paused(&all_jobs),
                        detail,
                    )
                };
                let weak = weak.clone();
                let shared = shared.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak.upgrade() else { return };
                    let (mut poll_errors, mut problems) = (poll_errors, problems);
                    if shared.is_locked() || !on_screen(&w) {
                        let mut held = lock_held(&shared);
                        for text in problems.drain(..).chain(poll_errors.drain(..)) {
                            held.hold(text);
                        }
                    }
                    if shared.is_locked() {
                        lock_tray();
                        return;
                    }
                    {
                        // The user may have clicked since the rows were made.
                        let shown: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
                        let selection = prune_selection(&shared, &shown);
                        for (row, id) in rows.iter_mut().zip(&shown) {
                            row.selected = selection.ids.contains(id);
                        }
                        let mut selected = rows.iter().zip(&paused).filter(|(r, _)| r.selected);
                        let selected_paused =
                            !selection.ids.is_empty() && selected.all(|(_, paused)| *paused);
                        show_jobs(&w, rows);
                        w.set_summary_text(summary.into());
                        w.set_selected_count(selection.ids.len() as i32);
                        w.set_selected_paused(selected_paused);
                        update_tray_status(&tray_tip, all_paused);
                        w.set_stats_headline(stat_rows(stat_lines.0));
                        w.set_stats_rows(stat_rows(stat_lines.1));
                        w.set_count_all(counts.all as i32);
                        w.set_count_downloading(counts.downloading as i32);
                        w.set_count_paused(counts.paused as i32);
                        w.set_count_seeding(counts.seeding as i32);
                        w.set_count_finished(counts.finished as i32);
                        w.set_count_attention(counts.attention as i32);
                        if let Some((v, id)) =
                            detail.filter(|(_, id)| selection.detail.as_ref() == Some(id))
                        {
                            w.set_selected_id(id.into());
                            w.set_detail_general(v.general.into());
                            w.set_detail_progress(v.progress);
                            w.set_detail_pieces(ModelRc::new(Rc::new(VecModel::from(v.pieces))));
                            w.set_detail_bar(ModelRc::new(Rc::new(VecModel::from(v.bar))));
                            w.set_detail_pieces_text(v.pieces_text.into());
                            if let Some(model) = changed_model(w.get_detail_peers(), v.peers) {
                                w.set_detail_peers(model);
                            }
                            if let Some(model) = changed_model(w.get_detail_trackers(), v.trackers)
                            {
                                w.set_detail_trackers(model);
                            }
                            w.set_detail_files(ModelRc::new(Rc::new(VecModel::from(v.files))));
                        }
                        sync_details(&w, &shared, &selection);
                        if files_ready {
                            let aw = lock_add_window(&shared).clone().and_then(|aw| aw.upgrade());
                            if let Some(aw) = aw {
                                if let Some(state) = lock_files(&shared).as_ref() {
                                    if matches!(
                                        state.kind,
                                        FileDialogKind::NewFile { .. }
                                            | FileDialogKind::NewMagnet { .. }
                                    ) {
                                        push_files_to_add(&aw, state);
                                    }
                                }
                            }
                            let fw = lock_files_window(&shared)
                                .clone()
                                .and_then(|fw| fw.upgrade());
                            if let Some(fw) = fw {
                                if let Some(state) = lock_files(&shared).as_ref() {
                                    if matches!(state.kind, FileDialogKind::Edit { .. }) {
                                        push_files_to_ui(&fw, state);
                                    }
                                }
                            }
                        }
                        if files_ready {
                            clear_fetch_status(&w);
                        }
                        let line = lock_refresh(&shared).after_poll(
                            &w.get_status(),
                            answers,
                            refreshed,
                            poll_errors,
                            problems,
                        );
                        if let Some(line) = line {
                            w.set_status(line.into());
                        }
                        show_held(&w, &shared);
                    }
                });
            }
        });
    }

    accept_dropped_torrents(&window, &shared);
    {
        let shared = shared.clone();
        window.on_restart_app(move || restart_app(&shared));
    }
    let _vpn_monitor = vpn_guard.and_then(|guard| {
        let events = shared.clone();
        vpn::spawn_monitor(
            settings.vpn_adapter.clone(),
            guard,
            shared.vpn_gate.clone(),
            move |list| handle_vpn_events(&events, list),
        )
        .inspect_err(|e| {
            // Without it a drop would go unnoticed: stay closed.
            shared.vpn_gate.store(false, Ordering::SeqCst);
            log::error!("vpn: cannot watch the connection: {e}");
        })
        .ok()
    });
    #[cfg(unix)]
    let _minimize_watch = watch_minimized(&window, &shared);

    automation_ui::wire(&window, &shared);
    let _calendar_clock = calendar_ui::wire(&window, &shared);

    // Tray icon: completion notices and "keep running in the tray".
    #[cfg(windows)]
    match tray::Tray::start({
        let shared = shared.clone();
        move |event| {
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || match event {
                tray::TrayEvent::Open => show_main_window(&shared),
                tray::TrayEvent::Toggle => toggle_main_window(&shared),
                tray::TrayEvent::AddFile => pick_and_open_add_file(&shared),
                tray::TrayEvent::AddLink => focus_add_link(&shared),
                tray::TrayEvent::TogglePauseAll => toggle_pause_all_from_tray(&shared),
                tray::TrayEvent::Quit => quit_app(&shared),
            });
        }
    }) {
        Ok(t) => {
            let shared_at_end = shared.clone();
            tray::on_session_end(move || save_for_session_end(&shared_at_end));
            *shared.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
        }
        Err(e) => eprintln!("pixeltorrent: tray unavailable: {e}"),
    }
    #[cfg(windows)]
    let has_tray = shared
        .tray
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();

    #[cfg(unix)]
    let desktop_tray = platform::tray_host_available()
        .then(|| {
            let tray = DesktopTray::new().ok()?;
            let open = shared.clone();
            tray.on_reopen(move || show_main_window(&open));
            let toggle = shared.clone();
            tray.on_toggle(move || toggle_main_window(&toggle));
            let file = shared.clone();
            tray.on_add_file(move || pick_and_open_add_file(&file));
            let link = shared.clone();
            tray.on_add_link(move || focus_add_link(&link));
            let pause = shared.clone();
            tray.on_toggle_pause(move || toggle_pause_all_from_tray(&pause));
            let quit = shared.clone();
            tray.on_quit_app(move || quit_app(&quit));
            Some(tray)
        })
        .flatten();
    #[cfg(unix)]
    let has_tray = desktop_tray.is_some();
    #[cfg(unix)]
    TRAY.set(desktop_tray);
    window.set_tray_available(has_tray);
    window.set_can_register(!cfg!(target_os = "macos"));

    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.window().on_close_requested(move || {
            if shared.to_tray.load(Ordering::Relaxed) && has_tray {
                // Keep running in the tray; save now in case of a crash later.
                save_stats_if_dirty(&shared);
                if let Some(w) = weak.upgrade() {
                    lock_window(&w, &shared);
                }
                return slint::CloseRequestResponse::HideWindow;
            }
            quit_app(&shared);
            slint::CloseRequestResponse::HideWindow
        });
    }

    // Links forwarded by later launches, and the ones this launch carries.
    let guard = instance_listener.map(|listener| {
        let shared = shared.clone();
        listener.serve(move |args| {
            let parsed = instance::parse_args(&args);
            let screenshots = parsed.screenshots;
            lock_launched(&shared).extend(parsed.items);
            let shared = shared.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if screenshots {
                    capture_screens(&shared);
                }
                handle_launch_items(&shared)
            });
        })
    });
    *shared.instance.lock().unwrap_or_else(|e| e.into_inner()) = guard;
    if launch.screenshots {
        // Give the window a moment to open and load its data first.
        let shared = shared.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(4), move || {
            capture_screens(&shared)
        });
    }
    {
        // First what still waited when the app was closed.
        let shared = shared.clone();
        let _ = slint::invoke_from_event_loop(move || {
            open_next_add(&shared);
            let none = lock_launched(&shared).is_empty();
            if !none {
                handle_launch_items(&shared);
            }
        });
    }

    #[cfg(unix)]
    quit_on_signals(&shared);

    // Started at login: stay in the tray until the user opens us.
    if !(launch.minimized && has_tray) {
        window.show().expect("window failed to open");
        show_held(&window, &shared);
    }
    slint::run_event_loop_until_quit().expect("slint event loop failed");
    stop_answering(&shared);
    // Let a delete finish, but not hang on a drive that is gone.
    let quitting = std::time::Instant::now();
    while Arc::strong_count(&shared.removing) > 1 {
        if quitting.elapsed() > instance::CLOSE_WAIT {
            log::warn!("quit while files were still being deleted");
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(since) = CLOSING_SINCE.get() {
        log_close_step("the whole close", *since);
    }
    let guard = shared
        .instance
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(guard) = guard {
        guard.lock_until_exit();
    }
    if shared.restart.load(Ordering::SeqCst) {
        let minimized = shared.restart_minimized.load(Ordering::SeqCst);
        if let Err(e) = instance::respawn(&instance::restart_args(&raw_args, minimized)) {
            error_box(
                "PixelTorrent could not restart",
                &format!("Please start PixelTorrent again: {e}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_conversion_uses_1024() {
        assert_eq!(fmt_limit_kbps(0), "∞");
        assert_eq!(fmt_limit_kbps(1), "1 kB/s");
        assert_eq!(fmt_limit_kbps(1024), "1.0 MB/s");
    }

    #[test]
    fn caps_text_shows_mode_and_caps() {
        let mut settings = Settings {
            per_torrent_cap: 50,
            total_cap: 200,
            max_active: 3,
            ..Default::default()
        };
        assert_eq!(
            caps_text(&settings),
            "Normal · per-torrent 50 · total 200 · max active 3"
        );
        settings.speed_reduced = true;
        assert!(caps_text(&settings).starts_with("Reduced · "));
    }

    #[test]
    fn facet_rows_seed_ticks_case_insensitively() {
        let options = rules::FacetOptions {
            resolutions: vec!["1080p".to_owned(), "720p".to_owned()],
            ..Default::default()
        };
        let ticks = vec![("Resolution".to_owned(), "1080P".to_owned())];
        let rows = facet_rows_with_ticks(&options, &ticks);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.value == "1080p" && r.checked));
        assert!(rows.iter().any(|r| r.value == "720p" && !r.checked));
    }

    #[test]
    fn facet_rows_keep_selected_values_missing_from_cache() {
        let options = rules::FacetOptions {
            resolutions: vec!["1080p".to_owned()],
            ..Default::default()
        };
        let ticks = vec![("Resolution".to_owned(), "2160p".to_owned())];
        let rows = facet_rows_with_ticks(&options, &ticks);
        assert!(rows
            .iter()
            .any(|r| r.category == "Resolution" && r.value == "2160p" && r.checked));
        assert!(rows
            .iter()
            .any(|r| r.category == "Resolution" && r.value == "1080p" && !r.checked));

        let prev: Vec<(String, String, bool)> = rows
            .iter()
            .map(|r| (r.category.to_string(), r.value.to_string(), r.checked))
            .collect();
        let rebuilt = facet_rows_with_checks(&options, &prev);
        assert!(rebuilt
            .iter()
            .any(|r| r.category == "Resolution" && r.value == "2160p" && r.checked));
        let filter = facet_filter_from_rows(&rebuilt);
        assert_eq!(filter.resolutions, vec!["2160p".to_owned()]);
    }
}
