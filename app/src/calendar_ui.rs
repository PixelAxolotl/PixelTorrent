//! Window glue for the Calendar tab. The logic is in `pixeltorrent::calendar`;
//! this file moves values between it and the `Cal` global, and runs the disk
//! reads and AniList requests off the UI thread.

use crate::{
    lock_engine, lock_main, lock_store, report_cmd_error, CalCard, CalDay, CalEntry, CalFeedRow,
    CalResult, Main, Shared,
};
use pixeltorrent::anilist::{self, AnilistClient, ScheduleSource};
use pixeltorrent::automation::local_offset_secs;
use pixeltorrent::calendar::{self, FollowPlan, Inputs};
use pixeltorrent::calendar_model::{AiringEpisode, AnilistShow, CalendarEntry};
use pixeltorrent::net::ProxyPlan;
use pixeltorrent::{following, missing, rss};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const TAB: i32 = 4;
/// How long a failed AniList fetch waits before trying on its own again.
const RETRY_SECS: u64 = 5 * 60;
/// Covers fetched per round, so a full week fills in as it goes.
const POSTERS_PER_ROUND: usize = 24;

/// Everything airing in one week, for the "All" view. Kept in memory only.
#[derive(Clone, Default)]
struct AllWeek {
    fetched_at: u64,
    attempted: u64,
    shows: Vec<AnilistShow>,
    airing: Vec<AiringEpisode>,
}

#[derive(Default)]
pub struct State(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// The same proxy plan feed fetches were started with.
    proxy: ProxyPlan,
    /// Set when the VPN kill switch holds feed checks.
    vpn: Option<Vpn>,
    week_offset: i32,
    /// "All" view; every start opens on "Bookmarked".
    show_all: bool,
    /// By the week's start.
    all: HashMap<u64, AllWeek>,
    selected: Option<String>,
    /// The last snapshot drawn, for the panel actions.
    inputs: Option<Arc<Inputs>>,
    entries: Vec<CalendarEntry>,
    drawn: Option<(calendar::Week, Vec<Option<PathBuf>>)>,
    /// A snapshot is being read; `again` asks for one more after it.
    building: bool,
    again: bool,
    fetching: bool,
    /// Fetch even if the cache is fresh (show added, AniList turned on).
    force: bool,
    last_attempt: u64,
    error: String,
    search: Option<Vec<AnilistShow>>,
    search_generation: u64,
    bad_posters: HashSet<u64>,
    /// Set while the Follow dialog was opened from the calendar.
    follow: Option<FollowPlan>,
}

impl Inner {
    fn entry(&self, key: &str) -> Option<&CalendarEntry> {
        self.entries.iter().find(|e| calendar::entry_key(e) == key)
    }

    /// The panel for the selected card.
    fn panel(&self) -> Option<calendar::Panel> {
        let inputs = self.inputs.as_ref()?;
        let entry = self.entry(self.selected.as_deref()?)?;
        Some(calendar::panel(inputs, entry, &local_offset_secs))
    }
}

/// One drawn snapshot.
struct Built {
    inputs: Arc<Inputs>,
    entries: Vec<CalendarEntry>,
    week: calendar::Week,
    posters: Vec<Option<PathBuf>>,
}

thread_local! {
    static IMAGES: RefCell<HashMap<PathBuf, Image>> = RefCell::default();
}

fn state(shared: &Shared) -> MutexGuard<'_, Inner> {
    shared.calendar.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// The VPN adapter and gate that feed checks use.
#[derive(Clone)]
pub struct Vpn {
    pub binding: Option<rss::HttpBinding>,
    pub gate: Arc<AtomicBool>,
}

pub fn set_network(shared: &Shared, plan: ProxyPlan, vpn: Option<Vpn>) {
    let mut s = state(shared);
    s.proxy = plan;
    s.vpn = vpn;
}

pub fn follow_context(shared: &Shared) -> Option<FollowPlan> {
    state(shared).follow.clone()
}

pub fn clear_follow_context(shared: &Shared) {
    state(shared).follow = None;
}

fn poster_dir() -> PathBuf {
    crate::data_dir().join("posters")
}

fn main_window(shared: &Arc<Shared>) -> Option<Main> {
    lock_main(shared).clone().and_then(|w| w.upgrade())
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(Rc::new(VecModel::from(items)))
}

fn build(shared: &Arc<Shared>) -> Result<Built, String> {
    let (offset, show_all) = {
        let s = state(shared);
        (s.week_offset, s.show_all)
    };
    let jobs = {
        let engine = lock_engine(shared);
        missing::jobs_snapshot(&engine.jobs())
    };
    let mut inputs = {
        let store = lock_store(shared);
        Inputs::load(&store, jobs, rss::now_unix()).map_err(|e| e.message)?
    };
    let tz = &local_offset_secs;
    if show_all {
        let start = calendar::week_bounds(inputs.now, offset, tz).0;
        if let Some(week) = state(shared).all.get(&start) {
            inputs.all = week.shows.clone();
            inputs.all_airing = week.airing.clone();
        }
    }
    let mut entries = calendar::week_entries(&inputs, offset, tz);
    if !show_all {
        entries.retain(|e| calendar::is_bookmarked(&inputs, e));
    }
    let week = calendar::week_from(&inputs, offset, tz, &entries);
    let dir = poster_dir();
    let posters = week
        .days
        .iter()
        .flat_map(|d| &d.cards)
        .map(|c| calendar::poster_file(&dir, c.anilist_id))
        .collect();
    Ok(Built {
        inputs: Arc::new(inputs),
        entries,
        week,
        posters,
    })
}

/// Redraw the tab if it is on screen. Takes no engine or store lock on the
/// calling (UI) thread.
pub fn refresh(shared: &Arc<Shared>) {
    if shared.is_locked() {
        return;
    }
    let Some(w) = main_window(shared) else { return };
    if w.get_active_tab() != TAB {
        return;
    }
    {
        let mut s = state(shared);
        if s.building {
            s.again = true;
            return;
        }
        s.building = true;
    }
    let shared = shared.clone();
    std::thread::spawn(move || {
        let built = build(&shared);
        let _ = slint::invoke_from_event_loop(move || {
            let again = {
                let mut s = state(&shared);
                s.building = false;
                std::mem::take(&mut s.again)
            };
            if let Some(w) = main_window(&shared).filter(|_| !shared.is_locked()) {
                apply(&w, &shared, built);
                // A stale snapshot must not use up a wanted fetch.
                if !again {
                    maybe_fetch(&w, &shared);
                }
            }
            if again {
                refresh(&shared);
            }
        });
    });
}

/// Draw at once, for screenshots. The caller holds no locks.
pub fn build_now(window: &Main, shared: &Arc<Shared>) {
    let built = build(shared);
    apply(window, shared, built);
}

/// Forget what was drawn (app lock).
pub fn clear(window: &Main, shared: &Arc<Shared>) {
    {
        let mut s = state(shared);
        s.selected = None;
        s.inputs = None;
        s.entries.clear();
        s.drawn = None;
        s.search = None;
        s.search_generation += 1;
        s.follow = None;
    }
    let cal = window.global::<crate::Cal>();
    cal.set_panel(0);
    cal.set_days(model(Vec::new()));
    cal.set_results(model(Vec::new()));
    cal.set_feed_rows(model(Vec::new()));
    cal.set_entry(CalEntry::default());
    cal.set_search("".into());
    cal.set_selected("".into());
}

fn service_badge(name: &str) -> (String, slint::Color) {
    let rgb = |r, g, b| slint::Color::from_rgb_u8(r, g, b);
    let lower = name.to_lowercase();
    let (letters, color) = if lower.contains("crunchyroll") {
        ("CR", rgb(244, 117, 33))
    } else if lower.contains("netflix") {
        ("N", rgb(229, 9, 20))
    } else if lower.contains("bilibili") {
        ("B", rgb(0, 161, 214))
    } else if lower.contains("prime video") {
        ("P", rgb(0, 168, 225))
    } else if lower.contains("disney") {
        ("D+", rgb(90, 140, 255))
    } else if lower.contains("hidive") {
        ("HD", rgb(0, 186, 255))
    } else {
        return (
            name.chars().take(2).collect::<String>().to_uppercase(),
            rgb(220, 220, 225),
        );
    };
    (letters.to_owned(), color)
}

fn poster_image(path: &PathBuf) -> Option<Image> {
    IMAGES.with(|cache| {
        if let Some(image) = cache.borrow().get(path) {
            return Some(image.clone());
        }
        let image = Image::load_from_path(path).ok()?;
        cache.borrow_mut().insert(path.clone(), image.clone());
        Some(image)
    })
}

fn day_rows(week: &calendar::Week, posters: &[Option<PathBuf>]) -> Vec<CalDay> {
    let mut posters = posters.iter();
    week.days
        .iter()
        .map(|day| {
            let cards = day
                .cards
                .iter()
                .map(|c| {
                    let image = posters
                        .next()
                        .and_then(|p| p.as_ref().and_then(poster_image));
                    let (letters, color) = service_badge(&c.service);
                    CalCard {
                        key: c.key.clone().into(),
                        time: c.time.clone().into(),
                        at: c.at as i32,
                        title: c.title.clone().into(),
                        episode: c.episode as i32,
                        service: c.service.clone().into(),
                        service_letters: letters.into(),
                        service_color: color,
                        badge: c.badge.into(),
                        followed: c.followed,
                        bookmarked: c.bookmarked,
                        estimated: c.estimated,
                        has_poster: image.is_some(),
                        poster: image.unwrap_or_default(),
                    }
                })
                .collect();
            CalDay {
                name: day.name.into(),
                date: day.date.clone().into(),
                today: day.today,
                now_index: day.now_index,
                cards: model(cards),
            }
        })
        .collect()
}

fn set_clock(window: &Main, start: u64) {
    let cal = window.global::<crate::Cal>();
    let now = rss::now_unix();
    cal.set_now((now as i64 - start as i64).clamp(i32::MIN.into(), i32::MAX.into()) as i32);
    cal.set_now_label(calendar::now_label(now, &local_offset_secs).into());
}

fn apply(window: &Main, shared: &Arc<Shared>, built: Result<Built, String>) {
    let cal = window.global::<crate::Cal>();
    let built = match built {
        Ok(b) => b,
        Err(e) => {
            cal.set_error(format!("Calendar unreadable: {e}").into());
            return;
        }
    };
    let redraw = {
        let mut s = state(shared);
        let drawn = (built.week.clone(), built.posters.clone());
        let redraw = s.drawn.as_ref() != Some(&drawn);
        s.drawn = Some(drawn);
        s.inputs = Some(built.inputs.clone());
        s.entries = built.entries;
        redraw
    };
    if redraw {
        cal.set_days(model(day_rows(&built.week, &built.posters)));
        cal.set_range(built.week.range.clone().into());
    }
    set_clock(window, built.week.start);
    let on = built.inputs.watch.anilist_enabled;
    let show_all = state(shared).show_all;
    cal.set_anilist(on);
    cal.set_show_all(show_all);
    cal.set_note(
        if show_all && !on {
            "Turn on the AniList schedule to see every show airing this week."
        } else if !show_all && built.week.beyond_schedule && on {
            "AniList times are only loaded for two weeks back and five weeks ahead."
        } else {
            ""
        }
        .into(),
    );
    show_status(window, shared);
    show_panel(window, shared);
    show_results(window, shared);
}

fn show_status(window: &Main, shared: &Arc<Shared>) {
    let cal = window.global::<crate::Cal>();
    let s = state(shared);
    cal.set_busy(s.fetching);
    let on = s.inputs.as_ref().is_some_and(|i| i.watch.anilist_enabled);
    cal.set_error(if on { s.error.as_str() } else { "" }.into());
}

fn show_panel(window: &Main, shared: &Arc<Shared>) {
    let cal = window.global::<crate::Cal>();
    if cal.get_panel() != 1 {
        cal.set_selected("".into());
        return;
    }
    let panel = {
        let s = state(shared);
        s.selected.clone().zip(s.panel())
    };
    let Some((key, p)) = panel else {
        cal.set_panel(0);
        cal.set_selected("".into());
        return;
    };
    cal.set_selected(key.into());
    cal.set_entry(CalEntry {
        title: p.title.into(),
        subtitle: p.subtitle.into(),
        followed: p.followed,
        future: p.future,
        show_auto: p.show_auto,
        auto_follow: p.auto_follow,
        listed: p.listed,
        bookmarked: p.bookmarked,
    });
    cal.set_feed_rows(model(
        p.rows
            .into_iter()
            .map(|r| CalFeedRow {
                feed_id: r.feed_id.into(),
                name: r.name.into(),
                release: r.release.into(),
                this_feed: r.this_feed,
            })
            .collect(),
    ));
}

/// The panel for the selected card, as the actions need it.
fn selected_panel(shared: &Arc<Shared>) -> Option<(Arc<Inputs>, calendar::Panel)> {
    let s = state(shared);
    s.inputs.clone().zip(s.panel())
}

fn close_panel(window: &Main, shared: &Shared) {
    let cal = window.global::<crate::Cal>();
    cal.set_panel(0);
    cal.set_selected("".into());
    state(shared).selected = None;
}

fn show_results(window: &Main, shared: &Arc<Shared>) {
    let cal = window.global::<crate::Cal>();
    if cal.get_panel() != 2 {
        return;
    }
    let s = state(shared);
    let Some(inputs) = s.inputs.as_ref() else {
        return;
    };
    let (title, shows) = match &s.search {
        Some(found) => ("SEARCH RESULTS", found.as_slice()),
        None => ("THIS SEASON", inputs.cache.seasonal.as_slice()),
    };
    let title = if shows.is_empty() {
        format!("{title}: nothing to show yet")
    } else {
        title.to_owned()
    };
    let rows = shows
        .iter()
        .map(|show| {
            let mut detail = show.services.join(", ");
            if let Some(n) = show.episodes_total {
                if !detail.is_empty() {
                    detail += " · ";
                }
                detail += &format!("{n} episodes");
            }
            CalResult {
                id: show.anilist_id.to_string().into(),
                title: show.title.clone().into(),
                detail: detail.into(),
                added: inputs
                    .watch
                    .shows
                    .iter()
                    .any(|w| w.anilist_id == show.anilist_id),
            }
        })
        .collect();
    cal.set_results_title(title.into());
    cal.set_results(model(rows));
}

/// Whether AniList may be asked right now. Read from disk before every
/// request, so turning it off stops what is already running.
fn allowed(shared: &Arc<Shared>) -> bool {
    lock_store(shared)
        .load_calendar_watch()
        .is_ok_and(|w| w.anilist_enabled)
}

/// A client that asks [`allowed`] before every request it makes.
fn gated_client(proxy: &ProxyPlan, shared: &Arc<Shared>) -> Result<AnilistClient, String> {
    let vpn = state(shared).vpn.clone();
    let open = |vpn: &Option<Vpn>| vpn.as_ref().is_none_or(|v| v.gate.load(Ordering::SeqCst));
    if !open(&vpn) {
        return Err(rss::WAITING_FOR_VPN.to_owned());
    }
    let binding = vpn.as_ref().and_then(|v| v.binding.clone());
    let shared = shared.clone();
    AnilistClient::from_plan_bound(proxy, binding.as_ref())
        .map(|c| c.with_gate(move || open(&vpn) && allowed(&shared)))
}

/// What one round of requests to AniList is for.
struct FetchJob {
    now: u64,
    proxy: ProxyPlan,
    inputs: Arc<Inputs>,
    /// Fetch the season list and the air times of the listed shows.
    schedule: bool,
    /// Fetch everything airing between these times, for the "All" view.
    all_week: Option<(u64, u64)>,
    /// Show id and address.
    posters: Vec<(u64, String)>,
}

#[derive(Default)]
struct Fetched {
    /// By the week's start.
    all_week: Option<(u64, AllWeek)>,
    bad_posters: Vec<u64>,
    /// Replaces the message shown; empty clears it.
    error: Option<String>,
}

impl Inner {
    /// What is due now, if anything, marked as being fetched.
    fn next_fetch(&mut self, now: u64) -> Option<FetchJob> {
        let inputs = self.inputs.clone()?;
        if self.fetching || !inputs.watch.anilist_enabled {
            return None;
        }
        let due = |fetched_at: u64, attempted: u64| {
            anilist::needs_refresh(fetched_at, now, true)
                && now.saturating_sub(attempted) >= RETRY_SECS
        };
        let schedule = self.force || due(inputs.cache.fetched_at, self.last_attempt);
        let dir = poster_dir();
        let mut posters = calendar::missing_posters(&dir, &inputs.watch);
        let mut all_week = None;
        if self.show_all {
            let (from, to) = calendar::week_bounds(now, self.week_offset, &local_offset_secs);
            let (fetched_at, attempted) = self
                .all
                .get(&from)
                .map_or((0, 0), |week| (week.fetched_at, week.attempted));
            all_week = due(fetched_at, attempted).then_some((from, to));
            posters.extend(calendar::missing_show_posters(&dir, &inputs.all));
        }
        let mut seen = HashSet::new();
        posters.retain(|(id, _)| !self.bad_posters.contains(id) && seen.insert(*id));
        posters.truncate(POSTERS_PER_ROUND);
        if !schedule && all_week.is_none() && posters.is_empty() {
            return None;
        }
        self.fetching = true;
        if schedule {
            self.force = false;
            self.last_attempt = now;
        }
        if let Some((from, _)) = all_week {
            self.all.entry(from).or_default().attempted = now;
        }
        Some(FetchJob {
            now,
            proxy: self.proxy.clone(),
            inputs,
            schedule,
            all_week,
            posters,
        })
    }
}

/// Ask AniList for what is due, off the UI thread, and redraw with it.
fn maybe_fetch(window: &Main, shared: &Arc<Shared>) {
    let job = state(shared).next_fetch(rss::now_unix());
    let Some(job) = job else { return };
    show_status(window, shared);
    let shared = shared.clone();
    std::thread::spawn(move || {
        let fetched = fetch(&shared, job);
        let _ = slint::invoke_from_event_loop(move || {
            keep_fetched(&shared, fetched);
            if let Some(w) = main_window(&shared) {
                show_status(&w, &shared);
            }
            refresh(&shared);
        });
    });
}

fn fetch(shared: &Arc<Shared>, job: FetchJob) -> Fetched {
    let mut out = Fetched::default();
    let client = match gated_client(&job.proxy, shared) {
        Ok(client) => client,
        Err(e) => {
            out.error = Some(e);
            out.bad_posters = job.posters.iter().map(|(id, _)| *id).collect();
            return out;
        }
    };
    if job.schedule {
        out.error = Some(match fetch_schedule(shared, &client, &job) {
            Ok(()) => String::new(),
            Err(e) => e,
        });
    }
    if let Some((from, to)) = job.all_week.filter(|_| allowed(shared)) {
        match client.airing_all(from, to) {
            Ok((shows, airing)) => {
                let week = AllWeek {
                    fetched_at: job.now,
                    attempted: job.now,
                    shows,
                    airing,
                };
                out.all_week = Some((from, week));
            }
            Err(e) => out.error = Some(format!("Cannot load every show: {e}")),
        }
    }
    for (id, url) in job.posters {
        if !allowed(shared) {
            break;
        }
        let saved = client
            .get_image(&url)
            .and_then(|bytes| calendar::save_poster(&poster_dir(), id, &bytes));
        if let Err(e) = saved {
            log::warn!("calendar poster {id}: {e}");
            out.bad_posters.push(id);
        }
    }
    out
}

/// Fetch and save the air times of the listed shows.
fn fetch_schedule(
    shared: &Arc<Shared>,
    client: &AnilistClient,
    job: &FetchJob,
) -> Result<(), String> {
    let shows = &job.inputs.watch.shows;
    let ids: Vec<u64> = shows.iter().map(|s| s.anilist_id).collect();
    let cache = calendar::fetch_schedule(client, &ids, job.now, &local_offset_secs, &|| {
        allowed(shared)
    })
    .map_err(|e| format!("{e}. Showing what was loaded before."))?;
    // Not kept if AniList was turned off meanwhile.
    if !allowed(shared) {
        return Ok(());
    }
    lock_store(shared)
        .save_calendar_cache(&cache)
        .map_err(|e| format!("Cannot save the schedule: {e}"))
}

fn keep_fetched(shared: &Arc<Shared>, fetched: Fetched) {
    let mut s = state(shared);
    s.fetching = false;
    s.bad_posters.extend(fetched.bad_posters);
    // Not kept if AniList was turned off meanwhile.
    if let Some((from, week)) = fetched.all_week.filter(|_| allowed(shared)) {
        s.all.insert(from, week);
    }
    if let Some(e) = fetched.error {
        if !e.is_empty() {
            log::warn!("calendar: {e}");
        }
        s.error = e;
    }
}

fn search(shared: &Arc<Shared>, query: String) {
    let (proxy, generation) = {
        let mut s = state(shared);
        s.search_generation += 1;
        if query.trim().is_empty() {
            s.search = None;
        }
        (s.proxy.clone(), s.search_generation)
    };
    if query.trim().is_empty() {
        refresh(shared);
        return;
    }
    let shared = shared.clone();
    std::thread::spawn(move || {
        if !allowed(&shared) {
            return;
        }
        let found = gated_client(&proxy, &shared).and_then(|c| c.search_shows(&query));
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut s = state(&shared);
                if s.search_generation != generation || shared.is_locked() {
                    return;
                }
                match found {
                    Ok(shows) => {
                        s.search = Some(shows);
                        s.error.clear();
                    }
                    Err(e) => s.error = e,
                }
            }
            if let Some(w) = main_window(&shared) {
                show_status(&w, &shared);
                show_results(&w, &shared);
            }
        });
    });
}

/// Run one change to the store from the UI thread, report it, and redraw.
fn change(
    window: &Main,
    shared: &Arc<Shared>,
    run: impl FnOnce(&pixeltorrent::store::Store) -> Result<(), pixeltorrent::commands::CmdError>,
) {
    let result = run(&lock_store(shared));
    if let Err(e) = result {
        report_cmd_error(window, "calendar", &e);
    }
    refresh(shared);
}

/// Connect the `Cal` callbacks. Keep the returned timer alive: it moves the
/// clock and redraws while the tab is shown.
pub fn wire(window: &Main, shared: &Arc<Shared>) -> slint::Timer {
    let cal = window.global::<crate::Cal>();
    macro_rules! on {
        ($register:ident, |$w:ident, $shared:ident $(, $arg:ident)*| $body:block) => {{
            let weak = window.as_weak();
            let $shared = shared.clone();
            cal.$register(move |$($arg),*| {
                let Some($w) = weak.upgrade() else { return };
                if $shared.is_locked() {
                    return;
                }
                $body
            });
        }};
    }
    on!(on_refresh, |_w, shared| {
        refresh(&shared);
    });
    on!(on_shift, |_w, shared, by| {
        {
            let mut s = state(&shared);
            s.week_offset = if by == 0 { 0 } else { s.week_offset + by };
        }
        refresh(&shared);
    });
    on!(on_set_anilist, |w, shared, on| {
        {
            let mut s = state(&shared);
            s.force = on;
            s.error.clear();
            s.bad_posters.clear();
            s.search = None;
            s.search_generation += 1;
            s.all.clear();
        }
        w.global::<crate::Cal>().set_anilist(on);
        change(&w, &shared, |store| {
            calendar::set_anilist_enabled(store, on)
        });
    });
    on!(on_set_view, |w, shared, all| {
        {
            let mut s = state(&shared);
            s.show_all = all;
            s.error.clear();
        }
        w.global::<crate::Cal>().set_show_all(all);
        refresh(&shared);
    });
    on!(on_bookmark, |w, shared, key| {
        let found = {
            let s = state(&shared);
            s.inputs.clone().zip(s.entry(&key).cloned())
        };
        let Some((inputs, entry)) = found else { return };
        // A newly listed show needs its air times kept.
        state(&shared).force = true;
        change(&w, &shared, |store| {
            calendar::toggle_bookmark(store, &inputs, &entry)
        });
    });
    on!(on_open_add, |w, shared| {
        let cal = w.global::<crate::Cal>();
        cal.set_panel(2);
        cal.set_search("".into());
        cal.set_results(model(Vec::new()));
        cal.set_results_title(SharedString::new());
        {
            let mut s = state(&shared);
            s.search = None;
            s.selected = None;
            // No season list yet: ask for it now.
            if s.inputs
                .as_ref()
                .is_some_and(|i| i.cache.seasonal.is_empty())
            {
                s.force = true;
            }
        }
        cal.set_selected("".into());
        show_results(&w, &shared);
        refresh(&shared);
    });
    on!(on_find, |_w, shared, query| {
        search(&shared, query.to_string());
    });
    on!(on_add, |w, shared, id| {
        let show = {
            let s = state(&shared);
            s.search
                .iter()
                .flatten()
                .chain(s.inputs.iter().flat_map(|i| &i.cache.seasonal))
                .find(|show| show.anilist_id.to_string() == id.as_str())
                .cloned()
        };
        let Some(show) = show else { return };
        state(&shared).force = true;
        change(&w, &shared, |store| calendar::add_show(store, &show));
    });
    on!(on_open, |w, shared, key| {
        state(&shared).selected = Some(key.to_string());
        w.global::<crate::Cal>().set_panel(1);
        show_panel(&w, &shared);
    });
    on!(on_close, |w, shared| {
        close_panel(&w, &shared);
    });
    on!(on_follow, |w, shared, feed_id, release| {
        let Some((inputs, panel)) = selected_panel(&shared) else {
            return;
        };
        let plan = calendar::follow_plan(&inputs, &panel, release.as_str());
        let show = plan.show.clone();
        let start = calendar::dialog_start(&inputs, &plan);
        state(&shared).follow = Some(plan);
        crate::open_follow_dialog(&w, &shared, feed_id, show.into(), release, start);
    });
    on!(on_unfollow, |w, shared| {
        let Some(id) = selected_panel(&shared).and_then(|(_, p)| p.series_id) else {
            return;
        };
        change(&w, &shared, |store| following::unfollow(store, &id));
        crate::refresh_follow_lists(&w, &shared);
    });
    on!(on_remove, |w, shared| {
        let Some((_, panel)) = selected_panel(&shared) else {
            return;
        };
        close_panel(&w, &shared);
        change(&w, &shared, |store| {
            calendar::remove_show(store, panel.anilist_id, panel.series_id.as_deref())
        });
        crate::refresh_follow_lists(&w, &shared);
    });
    on!(on_set_auto, |w, shared, on| {
        let Some((_, panel)) = selected_panel(&shared) else {
            return;
        };
        change(&w, &shared, |store| {
            calendar::set_auto_follow(store, panel.anilist_id, on)
        });
    });

    let timer = slint::Timer::default();
    let weak = window.as_weak();
    let shared = shared.clone();
    let mut tick = 0u32;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            let Some(w) = weak.upgrade() else { return };
            if shared.is_locked() || w.get_active_tab() != TAB || !w.window().is_visible() {
                return;
            }
            let start = state(&shared).drawn.as_ref().map(|d| d.0.start);
            if let Some(start) = start {
                set_clock(&w, start);
            }
            tick = tick.wrapping_add(1);
            if tick.is_multiple_of(5) {
                refresh(&shared);
            }
        },
    );
    timer
}
