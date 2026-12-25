//! The Calendar tab's logic: what the week and the side panel show, the
//! "my list" edits, auto-follow, and the AniList refresh. No window code;
//! `calendar_ui.rs` only copies these values into Slint.

use crate::anilist::{self, ScheduleSource};
use crate::calendar_model::{AiringEpisode, AnilistShow, CalendarEntry, EntryState, WatchedShow};
use crate::commands::{self, CmdError};
use crate::following::{self, FollowExtra, FollowOptions};
use crate::history::EpisodeHistory;
use crate::missing::JobSnap;
use crate::release;
use crate::schedule::{self, FeedItems, WeekInput};
use crate::series::{FollowStart, Series};
use crate::store::{CachedEntry, CalendarCache, CalendarWatch, EpisodeHistoryEntry, Feed, Store};
use std::path::{Path, PathBuf};

const DAY: u64 = 86_400;
const WEEK: u64 = 7 * DAY;
/// AniList times are loaded this far around the current week.
pub const WEEKS_BACK: u64 = 2;
pub const WEEKS_AHEAD: u64 = 5;
/// Shows per airing request, so the result pages never cut a batch short.
const IDS_PER_BATCH: usize = 20;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Everything read from disk (and the engine) to draw the tab.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub watch: CalendarWatch,
    pub cache: CalendarCache,
    pub series: Vec<Series>,
    pub feeds: Vec<Feed>,
    pub caches: Vec<(String, Vec<CachedEntry>)>,
    pub history: EpisodeHistory,
    pub jobs: Vec<JobSnap>,
    pub now: u64,
    /// Everything else airing in the shown week. Only filled for the "All"
    /// view; none of it is saved unless bookmarked.
    pub all: Vec<AnilistShow>,
    pub all_airing: Vec<AiringEpisode>,
}

impl Inputs {
    /// Snapshot the store. An unreadable calendar list or feed file is an
    /// error; an unreadable AniList cache or history only empties it.
    pub fn load(store: &Store, jobs: Vec<JobSnap>, now: u64) -> Result<Self, CmdError> {
        Ok(Self {
            watch: store.load_calendar_watch()?,
            cache: store.load_calendar_cache().unwrap_or_default(),
            series: store.load_series()?,
            feeds: store.load_feeds()?,
            caches: store.load_all_entry_caches()?,
            history: match store.episode_history_entry() {
                EpisodeHistoryEntry::Loaded(h) => h,
                _ => EpisodeHistory::default(),
            },
            jobs,
            now,
            all: Vec::new(),
            all_airing: Vec::new(),
        })
    }

    fn entries_of(&self, feed_id: &str) -> &[CachedEntry] {
        self.caches
            .iter()
            .find(|(id, _)| id == feed_id)
            .map_or(&[], |(_, list)| list.as_slice())
    }
}

/// The name a feed goes by: its own, else the host of its address.
pub fn feed_name(feed: &Feed) -> String {
    let name = feed.name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    let host = url::Url::parse(&feed.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    match host {
        Some(h) => h.strip_prefix("www.").unwrap_or(&h).to_owned(),
        None => feed.url.clone(),
    }
}

fn series_by_id<'a>(series: &'a [Series], id: Option<&str>) -> Option<&'a Series> {
    let id = id?;
    series.iter().find(|s| s.id == id)
}

/// The series a listed show belongs to: the linked one, else a followed
/// series under the same name (followed from the Following tab).
pub fn series_of<'a>(show: &WatchedShow, series: &'a [Series]) -> Option<&'a Series> {
    if let Some(s) = series_by_id(series, show.series_id.as_deref()) {
        return Some(s);
    }
    let all = || std::iter::once(&show.title).chain(&show.aliases);
    // A show followed under its plain name carries on into a later season.
    let plain = all().filter_map(|n| schedule::sequel_of(n)).map(|(n, _)| n);
    let names: Vec<String> = all()
        .map(|n| crate::series::fold_title(n))
        .chain(plain)
        .filter(|n| !n.is_empty())
        .collect();
    series.iter().filter(|s| s.monitored).find(|s| {
        std::iter::once(&s.title)
            .chain(&s.aliases)
            .any(|a| names.contains(&crate::series::fold_title(a)))
    })
}

/// UTC seconds of local midnight at the start of `day` (days since 1970).
fn day_start(day: i64, tz: &dyn Fn(u64) -> i64) -> u64 {
    let midnight = day * DAY as i64;
    // The offset is asked for at a time that itself depends on it.
    let guess = midnight - tz(midnight.max(0) as u64);
    (midnight - tz(guess.max(0) as u64)).max(0) as u64
}

/// Sunday-start week `offset` weeks from the current one, as UTC seconds.
/// Both ends are local midnights, so a week with a clock change is an hour
/// shorter or longer and weeks never overlap or leave a gap.
pub fn week_bounds(now: u64, offset: i32, tz: &dyn Fn(u64) -> i64) -> (u64, u64) {
    let today = local_day(now, tz);
    let sunday = today - (today + 4).rem_euclid(7) + 7 * i64::from(offset);
    (day_start(sunday, tz), day_start(sunday + 7, tz))
}

/// The week's entries, sorted by air time. With AniList off only the learned
/// rhythm of followed shows is used.
pub fn week_entries(inputs: &Inputs, offset: i32, tz: &dyn Fn(u64) -> i64) -> Vec<CalendarEntry> {
    let (start, end) = week_bounds(inputs.now, offset, tz);
    let mut watched = inputs.watch.shows.clone();
    let mut airing = Vec::new();
    if inputs.watch.anilist_enabled {
        let unlisted = inputs
            .all
            .iter()
            .filter(|a| listed(inputs, a.anilist_id).is_none());
        watched.extend(unlisted.map(watched_show));
        airing.extend_from_slice(&inputs.cache.episodes);
        // The week's full schedule also covers a show bookmarked from it that
        // the list's own fetch has not reached yet.
        let cached = |id: u64| inputs.cache.episodes.iter().any(|c| c.anilist_id == id);
        airing.extend(
            inputs
                .all_airing
                .iter()
                .filter(|e| !cached(e.anilist_id))
                .cloned(),
        );
    }
    for show in &mut watched {
        show.series_id = series_of(show, &inputs.series).map(|s| s.id.clone());
    }
    let names: Vec<String> = inputs.feeds.iter().map(feed_name).collect();
    let feeds: Vec<FeedItems> = inputs
        .feeds
        .iter()
        .zip(&names)
        .map(|(f, name)| FeedItems {
            feed_id: &f.id,
            feed_name: name,
            feed_url: &f.url,
            entries: inputs.entries_of(&f.id),
        })
        .collect();
    schedule::build_week(&WeekInput {
        week_start_unix: start,
        week_end_unix: end,
        now_unix: inputs.now,
        tz_offset_secs: tz(start),
        watched: &watched,
        airing: &airing,
        series: &inputs.series,
        feeds: &feeds,
        history: &inputs.history,
        jobs: &inputs.jobs,
    })
}

/// The entry for an AniList show on the user's list.
fn listed(inputs: &Inputs, anilist_id: u64) -> Option<&WatchedShow> {
    inputs
        .watch
        .shows
        .iter()
        .find(|w| anilist_id != 0 && w.anilist_id == anilist_id)
}

fn watched_show(show: &AnilistShow) -> WatchedShow {
    WatchedShow {
        anilist_id: show.anilist_id,
        title: show.title.clone(),
        aliases: show.aliases.clone(),
        auto_follow: false,
        series_id: None,
        service: show.services.first().cloned(),
        poster_url: show.poster_url.clone(),
    }
}

/// Bookmarked shows make up the calendar's default view: the listed and the
/// followed ones, less the followed ones the user took the bookmark off.
pub fn is_bookmarked(inputs: &Inputs, e: &CalendarEntry) -> bool {
    if e.followed {
        !e.series_id
            .as_ref()
            .is_some_and(|id| inputs.watch.hidden_series.contains(id))
    } else {
        listed(inputs, e.anilist_id).is_some()
    }
}

/// Click on a card's bookmark. Never starts or stops a download: a followed
/// show stays followed, and another one is only put on or taken off the list.
pub fn toggle_bookmark(store: &Store, inputs: &Inputs, e: &CalendarEntry) -> Result<(), CmdError> {
    match &e.series_id {
        Some(id) if e.followed => {
            let hide = is_bookmarked(inputs, e);
            edit_watch(store, |w| {
                w.hidden_series.retain(|h| h != id);
                if hide {
                    w.hidden_series.push(id.clone());
                }
            })
        }
        _ if listed(inputs, e.anilist_id).is_some() => {
            edit_watch(store, |w| w.shows.retain(|s| s.anilist_id != e.anilist_id))
        }
        _ => match inputs.all.iter().find(|a| a.anilist_id == e.anilist_id) {
            Some(show) => add_show(store, show),
            None => Ok(()),
        },
    }
}

/// Identifies one card across rebuilds.
pub fn entry_key(e: &CalendarEntry) -> String {
    format!(
        "{}:{}:{}",
        e.anilist_id,
        e.series_id.as_deref().unwrap_or(""),
        e.episode
    )
}

/// The small label on a card; empty shows none.
pub fn badge(e: &CalendarEntry) -> &'static str {
    match e.state {
        EntryState::Done => "done",
        EntryState::Downloading => "downloading",
        EntryState::Held => "held",
        EntryState::InFeeds => "feeds",
        _ if !e.followed => "watching",
        _ => "",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub key: String,
    /// Local "HH:MM".
    pub time: String,
    /// Seconds after the start of the week, for the countdown.
    pub at: i64,
    pub title: String,
    pub episode: u32,
    pub service: String,
    pub badge: &'static str,
    pub followed: bool,
    pub estimated: bool,
    pub bookmarked: bool,
    pub anilist_id: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Day {
    pub name: &'static str,
    /// "Dec 24".
    pub date: String,
    pub today: bool,
    pub cards: Vec<Card>,
    /// How many of today's cards are above the "now" marker; -1 on other days.
    pub now_index: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Week {
    /// "Dec 20 to Dec 26, 2026".
    pub range: String,
    pub days: Vec<Day>,
    /// UTC seconds of the week's start; `Card::at` counts from here.
    pub start: u64,
    /// The week is outside the range AniList times are loaded for.
    pub beyond_schedule: bool,
}

/// `(year, month 1..=12, day)` of a day number since 1970-01-01.
fn civil(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as usize, day)
}

fn local_day(t: u64, tz: &dyn Fn(u64) -> i64) -> i64 {
    (t as i64 + tz(t)).div_euclid(DAY as i64)
}

fn clock(t: u64, tz: &dyn Fn(u64) -> i64) -> String {
    let secs = (t as i64 + tz(t)).rem_euclid(DAY as i64);
    format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

fn short_date(day: i64) -> String {
    let (_, m, d) = civil(day);
    format!("{} {d}", MONTHS[m - 1])
}

/// "14:05 GMT+8", for the "now" marker.
pub fn now_label(now: u64, tz: &dyn Fn(u64) -> i64) -> String {
    let off = tz(now);
    let (sign, abs) = if off < 0 { ('-', -off) } else { ('+', off) };
    let mut zone = format!("GMT{sign}{}", abs / 3600);
    if abs % 3600 != 0 {
        zone += &format!(":{:02}", abs % 3600 / 60);
    }
    format!("{} {zone}", clock(now, tz))
}

/// The seven columns of a week.
pub fn week(inputs: &Inputs, offset: i32, tz: &dyn Fn(u64) -> i64) -> Week {
    let entries = week_entries(inputs, offset, tz);
    week_from(inputs, offset, tz, &entries)
}

/// [`week`] from entries already built by [`week_entries`].
pub fn week_from(
    inputs: &Inputs,
    offset: i32,
    tz: &dyn Fn(u64) -> i64,
    entries: &[CalendarEntry],
) -> Week {
    let (start, _) = week_bounds(inputs.now, offset, tz);
    // Noon of the first day, so a DST shift cannot move it to the day before.
    let first = local_day(start + DAY / 2, tz);
    let today = local_day(inputs.now, tz);
    let mut days: Vec<Day> = WEEKDAYS
        .iter()
        .zip(first..)
        .map(|(name, day)| Day {
            name,
            date: short_date(day),
            today: day == today,
            cards: Vec::new(),
            now_index: if day == today { 0 } else { -1 },
        })
        .collect();
    for e in entries {
        let index = (local_day(e.air_unix, tz) - first).clamp(0, 6) as usize;
        let day = &mut days[index];
        if day.today && e.air_unix <= inputs.now {
            day.now_index += 1;
        }
        day.cards.push(Card {
            key: entry_key(e),
            time: clock(e.air_unix, tz),
            at: e.air_unix as i64 - start as i64,
            // "Watching" means on the list; other shows carry no label.
            badge: match badge(e) {
                "watching" if listed(inputs, e.anilist_id).is_none() => "",
                label => label,
            },
            bookmarked: is_bookmarked(inputs, e),
            title: e.title.clone(),
            episode: e.episode,
            service: e.service.clone().unwrap_or_default(),
            followed: e.followed,
            estimated: e.estimated,
            anilist_id: e.anilist_id,
        });
    }
    let (year, _, _) = civil(first + 6);
    Week {
        range: format!("{} to {}, {year}", short_date(first), short_date(first + 6)),
        days,
        start,
        beyond_schedule: offset < -(WEEKS_BACK as i32) || offset > WEEKS_AHEAD as i32,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRow {
    pub feed_id: String,
    pub name: String,
    /// Release title; empty when this feed does not carry the episode.
    pub release: String,
    /// The show already downloads from this feed only.
    pub this_feed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Panel {
    pub title: String,
    /// "Episode 12 · Thu Dec 24, 00:00 · Crunchyroll".
    pub subtitle: String,
    pub followed: bool,
    /// Not out yet and in no feed.
    pub future: bool,
    pub rows: Vec<FeedRow>,
    /// The auto-follow box applies (listed, not followed, not out).
    pub show_auto: bool,
    pub auto_follow: bool,
    pub anilist_id: u64,
    pub series_id: Option<String>,
    pub listed: bool,
    pub bookmarked: bool,
}

/// The side panel for one entry.
pub fn panel(inputs: &Inputs, e: &CalendarEntry, tz: &dyn Fn(u64) -> i64) -> Panel {
    let listed = listed(inputs, e.anilist_id);
    let series = series_by_id(&inputs.series, e.series_id.as_deref());
    let day = local_day(e.air_unix, tz);
    let mut subtitle = format!(
        "Episode {} · {} {}, {}",
        e.episode,
        WEEKDAYS[(day + 4).rem_euclid(7) as usize],
        short_date(day),
        clock(e.air_unix, tz)
    );
    if let Some(service) = &e.service {
        subtitle += &format!(" · {service}");
    }
    if e.estimated {
        subtitle += " · estimated from past releases";
    }
    let future = e.air_unix > inputs.now && e.feeds.is_empty();
    let rows = inputs
        .feeds
        .iter()
        .map(|f| FeedRow {
            feed_id: f.id.clone(),
            name: feed_name(f),
            release: e
                .feeds
                .iter()
                .find(|r| r.feed_id == f.id)
                .map(|r| r.title.clone())
                .unwrap_or_default(),
            this_feed: e.followed && series.is_some_and(|s| s.feed_urls == [f.url.clone()]),
        })
        .collect();
    Panel {
        title: e.title.clone(),
        subtitle,
        followed: e.followed,
        future,
        rows,
        show_auto: listed.is_some() && !e.followed && e.air_unix > inputs.now,
        auto_follow: listed.is_some_and(|w| w.auto_follow),
        anilist_id: e.anilist_id,
        series_id: e.series_id.clone(),
        listed: listed.is_some(),
        bookmarked: is_bookmarked(inputs, e),
    }
}

/// What the Follow dialog needs when opened from the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowPlan {
    pub anilist_id: u64,
    /// Show title handed to the dialog.
    pub show: String,
    pub extra: FollowExtra,
    /// An "All" view show that goes on the list once it is followed.
    pub new_show: Option<AnilistShow>,
}

/// `feed_id` empty means every feed; `release` is that feed's release title
/// (empty when there is none).
pub fn follow_plan(inputs: &Inputs, panel: &Panel, release_title: &str) -> FollowPlan {
    let listed = listed(inputs, panel.anilist_id);
    let series = series_by_id(&inputs.series, panel.series_id.as_deref());
    let new_show = listed
        .is_none()
        .then(|| inputs.all.iter().find(|a| a.anilist_id == panel.anilist_id))
        .flatten();
    let watched = new_show.map(watched_show);
    let mut plan = plan_for(
        listed.or(watched.as_ref()),
        series,
        &panel.title,
        release_title,
    );
    plan.new_show = new_show.cloned();
    plan
}

fn plan_for(
    listed: Option<&WatchedShow>,
    series: Option<&Series>,
    title: &str,
    release_title: &str,
) -> FollowPlan {
    let parsed = release::parse(release_title).title;
    // The name the feed uses, like a follow from the Following tab.
    let show = series
        .map(|s| s.title.clone())
        .or_else(|| parsed.clone())
        .unwrap_or_else(|| title.to_owned());
    let mut aliases = Vec::new();
    if let Some(w) = listed {
        aliases.push(w.title.clone());
        aliases.extend(w.aliases.iter().cloned());
    }
    aliases.extend(parsed);
    FollowPlan {
        anilist_id: listed.map_or(0, |w| w.anilist_id),
        show,
        extra: FollowExtra {
            series_id: series.map(|s| s.id.clone()),
            aliases,
            only_this_feed: true,
        },
        new_show: None,
    }
}

/// How the Follow dialog opens for this plan: the start choice and the
/// episode box. A show that is already followed keeps its starting point, so
/// switching feeds does not ask for its whole backlog.
pub fn dialog_start(inputs: &Inputs, plan: &FollowPlan) -> (FollowStart, String) {
    let series =
        series_by_id(&inputs.series, plan.extra.series_id.as_deref()).filter(|s| s.monitored);
    let from = |(season, ep): (u32, u32)| {
        let text = match season {
            0 => ep.to_string(),
            s => format!("S{s:02}E{ep:02}"),
        };
        (FollowStart::FromEpisode, text)
    };
    match series.map(|s| (s.follow_start, s.follow_from, s.follow_after)) {
        Some((FollowStart::FromEpisode, Some(point), _)) => from(point),
        // "After episode 7" is "from episode 8"; asking for "future" again
        // would move the point past the episode being switched to.
        Some((FollowStart::FutureOnly, _, Some((s, ep)))) => from((s, ep.saturating_add(1))),
        _ => (FollowStart::AllCached, String::new()),
    }
}

/// Change the calendar list. A list that cannot be read is left alone.
fn edit_watch(store: &Store, edit: impl FnOnce(&mut CalendarWatch)) -> Result<(), CmdError> {
    let mut watch = store.load_calendar_watch()?;
    let before = watch.clone();
    edit(&mut watch);
    if watch != before {
        store.save_calendar_watch(&watch)?;
    }
    Ok(())
}

pub fn set_anilist_enabled(store: &Store, enabled: bool) -> Result<(), CmdError> {
    edit_watch(store, |w| w.anilist_enabled = enabled)
}

/// Add a show from AniList to "my list" (once).
pub fn add_show(store: &Store, show: &AnilistShow) -> Result<(), CmdError> {
    edit_watch(store, |w| {
        if w.shows.iter().any(|s| s.anilist_id == show.anilist_id) {
            return;
        }
        w.shows.push(watched_show(show));
    })
}

pub fn set_auto_follow(store: &Store, anilist_id: u64, on: bool) -> Result<(), CmdError> {
    edit_watch(store, |w| {
        for s in w.shows.iter_mut().filter(|s| s.anilist_id == anilist_id) {
            s.auto_follow = on;
        }
    })
}

/// Link a listed show to the series just followed for it.
pub fn link_followed(store: &Store, anilist_id: u64, series_id: &str) -> Result<(), CmdError> {
    edit_watch(store, |w| {
        for s in w.shows.iter_mut().filter(|s| s.anilist_id == anilist_id) {
            s.series_id = Some(series_id.to_owned());
            // Unfollowing later must not be undone by auto-follow.
            s.auto_follow = false;
        }
    })
}

/// Take a show off the calendar: stop following it (history and files stay)
/// and drop it from the list.
pub fn remove_show(
    store: &Store,
    anilist_id: u64,
    series_id: Option<&str>,
) -> Result<(), CmdError> {
    if let Some(id) = series_id {
        if store
            .load_series()?
            .iter()
            .any(|s| s.id == id && s.monitored)
        {
            following::unfollow(store, id)?;
        }
    }
    if anilist_id != 0 {
        edit_watch(store, |w| w.shows.retain(|s| s.anilist_id != anilist_id))?;
    }
    Ok(())
}

/// Feed id, release title, season and episode.
type Release = (String, String, Option<u32>, u32);
/// Higher is newer and better: season, episode, quality, time.
type Rank = (u32, u32, u32, u64);

/// Whether a feed item can be the episode the user is waiting for, not an
/// older season or another show of the same name. `airing` holds the known air
/// times of this show.
fn is_current(airing: &[&AiringEpisode], episode: u32, time: u64, now: u64) -> bool {
    let time = time.min(now);
    if airing.is_empty() {
        return time + 2 * WEEK >= now;
    }
    match airing.iter().find(|a| a.episode == episode) {
        // Some releases come out a little before the listed time.
        Some(a) => time + 2 * DAY >= a.air_unix,
        // Newer than everything AniList told us (an old cache).
        None => airing
            .iter()
            .all(|a| a.episode < episode && a.air_unix <= time),
    }
}

/// Newest single episode of a listed show that any feed carries.
fn newest_release(
    show: &WatchedShow,
    series: Option<&Series>,
    airing: &[&AiringEpisode],
    now: u64,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
) -> Option<Release> {
    let mut best: Option<(Rank, Release)> = None;
    for (feed_id, entries) in caches {
        if !feeds.iter().any(|f| &f.id == feed_id) {
            continue;
        }
        for entry in entries {
            let Some((season, ep)) =
                schedule::matches_show(&show.title, &show.aliases, series, &entry.title)
            else {
                continue;
            };
            if !is_current(airing, ep, entry.time, now) {
                continue;
            }
            let rank = (
                season.unwrap_or(0),
                ep,
                following::release_rank(&entry.title),
                entry.time,
            );
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, (feed_id.clone(), entry.title.clone(), season, ep)));
            }
        }
    }
    best.map(|(_, found)| found)
}

/// Follow every auto-follow show that a feed now carries: that episode and
/// the ones after it. Returns `(notices, problems)`.
pub fn auto_follow(store: &Store, now: u64) -> (Vec<String>, Vec<String>) {
    let mut notices = Vec::new();
    let mut problems = Vec::new();
    let watch = match store.load_calendar_watch() {
        Ok(w) => w,
        Err(e) => return (notices, vec![format!("calendar: {e}")]),
    };
    let wanted: Vec<&WatchedShow> = watch.shows.iter().filter(|s| s.auto_follow).collect();
    if wanted.is_empty() {
        return (notices, problems);
    }
    let loaded = (|| {
        Ok::<_, crate::store::StoreError>((
            store.load_feeds()?,
            store.load_all_entry_caches()?,
            store.load_series()?,
        ))
    })();
    let (feeds, caches, series) = match loaded {
        Ok(v) => v,
        Err(e) => return (notices, vec![format!("calendar auto-follow: {e}")]),
    };
    let schedule = store.load_calendar_cache().unwrap_or_default().episodes;
    for show in wanted {
        let existing = series_of(show, &series);
        if let Some(s) = existing.filter(|s| s.monitored) {
            if let Err(e) = link_followed(store, show.anilist_id, &s.id) {
                problems.push(format!("calendar: {}", e.message));
            }
            continue;
        }
        let airing: Vec<&AiringEpisode> = schedule
            .iter()
            .filter(|e| e.anilist_id == show.anilist_id)
            .collect();
        let Some((feed_id, release_title, season, episode)) =
            newest_release(show, existing, &airing, now, &feeds, &caches)
        else {
            continue;
        };
        let mut plan = plan_for(Some(show), existing, &show.title, &release_title);
        // Nobody chose this feed: a show followed before keeps its feeds.
        plan.extra.only_this_feed = false;
        let options = FollowOptions {
            seasons: None,
            start: FollowStart::FromEpisode,
            // Season 0 means absolute numbering. A bare number would be read
            // as the newest season in the feed, which may be another one.
            from: Some((Some(season.unwrap_or(0)), episode)),
            codec: None,
            per_day: None,
        };
        let followed = commands::confirm_follow_with(
            store,
            &feed_id,
            &plan.show,
            &release_title,
            &options,
            now,
            &plan.extra,
        )
        .and_then(|(id, preview)| {
            link_followed(store, show.anilist_id, &id)?;
            Ok(preview)
        });
        match followed {
            Ok(preview) => notices.push(format!("Following {}. {}", show.title, preview.summary())),
            Err(e) => problems.push(format!(
                "calendar auto-follow {}: {}",
                show.title, e.message
            )),
        }
    }
    (notices, problems)
}

/// Fetch the season list and the air times of `ids`. `allowed` is asked
/// before every request, so turning AniList off stops the rest.
pub fn fetch_schedule(
    source: &dyn ScheduleSource,
    ids: &[u64],
    now: u64,
    tz: &dyn Fn(u64) -> i64,
    allowed: &dyn Fn() -> bool,
) -> Result<CalendarCache, String> {
    const OFF: &str = "AniList is off";
    let (this_week, _) = week_bounds(now, 0, tz);
    let from = this_week.saturating_sub(WEEKS_BACK * WEEK);
    let to = this_week + (WEEKS_AHEAD + 1) * WEEK;
    if !allowed() {
        return Err(OFF.to_owned());
    }
    let seasonal = source.seasonal_shows()?;
    let mut episodes = Vec::new();
    for batch in ids.chunks(IDS_PER_BATCH) {
        if !allowed() {
            return Err(OFF.to_owned());
        }
        episodes.extend(source.airing_in_range(batch, from, to)?);
    }
    Ok(CalendarCache {
        episodes,
        seasonal,
        fetched_at: now,
    })
}

/// Where a show's cover is kept, when it has been downloaded.
pub fn poster_file(dir: &Path, anilist_id: u64) -> Option<PathBuf> {
    ["jpg", "png"]
        .iter()
        .map(|ext| dir.join(format!("{anilist_id}.{ext}")))
        .find(|p| p.is_file())
}

/// Listed shows whose cover should be downloaded: an AniList https address
/// and no file yet.
pub fn missing_posters(dir: &Path, watch: &CalendarWatch) -> Vec<(u64, String)> {
    if !watch.anilist_enabled {
        return Vec::new();
    }
    wanted_posters(
        dir,
        watch
            .shows
            .iter()
            .map(|s| (s.anilist_id, s.poster_url.as_ref())),
    )
}

/// The same for the shows of the "All" view.
pub fn missing_show_posters(dir: &Path, shows: &[AnilistShow]) -> Vec<(u64, String)> {
    wanted_posters(
        dir,
        shows.iter().map(|s| (s.anilist_id, s.poster_url.as_ref())),
    )
}

fn wanted_posters<'a>(
    dir: &Path,
    shows: impl Iterator<Item = (u64, Option<&'a String>)>,
) -> Vec<(u64, String)> {
    shows
        .filter(|(id, _)| poster_file(dir, *id).is_none())
        .filter_map(|(id, url)| Some((id, url?.clone())))
        .filter(|(_, url)| anilist::is_anilist_url(url))
        .collect()
}

/// Keep a downloaded cover. Anything but a JPEG or PNG is refused.
pub fn save_poster(dir: &Path, anilist_id: u64, bytes: &[u8]) -> Result<(), String> {
    let ext = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else {
        return Err("poster is not a JPEG or PNG".to_owned());
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Written aside first so a half file is never shown.
    let part = dir.join(format!("{anilist_id}.part"));
    std::fs::write(&part, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&part, dir.join(format!("{anilist_id}.{ext}"))).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Thursday 2026-12-24 12:00 UTC.
    const NOW: u64 = 1_798_113_600;

    fn utc(_: u64) -> i64 {
        0
    }

    fn temp_store(tag: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pixeltorrent-calendar-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        (Store::open(&dir).unwrap(), dir)
    }

    fn show(id: u64, title: &str) -> AnilistShow {
        AnilistShow {
            anilist_id: id,
            title: title.to_owned(),
            aliases: vec!["Tsuki".to_owned()],
            episodes_total: None,
            services: vec!["Crunchyroll".to_owned()],
            poster_url: Some("https://s4.anilist.co/x.jpg".to_owned()),
        }
    }

    fn feed() -> Feed {
        serde_json::from_value(serde_json::json!({
            "id": "f1", "url": "https://one.example/rss", "filter": "", "last_seen": null, "seen": []
        }))
        .unwrap()
    }

    fn release(episode: u32) -> CachedEntry {
        CachedEntry {
            title: format!("[Grp] Tsuki - {episode:02} [1080p].mkv"),
            link: format!("magnet:?xt={episode}"),
            time: NOW - 3600,
            key: format!("k{episode}"),
        }
    }

    fn inputs(enabled: bool) -> Inputs {
        let mut i = Inputs {
            now: NOW,
            feeds: vec![feed()],
            ..Default::default()
        };
        i.watch.anilist_enabled = enabled;
        i.watch.shows.push(WatchedShow {
            anilist_id: 1,
            title: "Moon".to_owned(),
            aliases: vec!["Tsuki".to_owned()],
            auto_follow: false,
            series_id: None,
            service: None,
            poster_url: None,
        });
        for (episode, air_unix) in [(1, NOW - 3600), (2, NOW + 3600)] {
            i.cache.episodes.push(AiringEpisode {
                anilist_id: 1,
                episode,
                air_unix,
            });
        }
        i
    }

    #[test]
    fn week_splits_days_and_places_now() {
        let w = week(&inputs(true), 0, &utc);
        assert_eq!(w.range, "Dec 20 to Dec 26, 2026");
        assert_eq!(w.days.len(), 7);
        let thu = &w.days[4];
        assert!(thu.today);
        assert_eq!((thu.name, thu.date.as_str()), ("Thu", "Dec 24"));
        assert_eq!(thu.cards.len(), 2);
        assert_eq!(thu.now_index, 1);
        assert_eq!(thu.cards[1].time, "13:00");
        assert_eq!(thu.cards[1].badge, "watching");
        assert!(w.days[0].cards.is_empty());
        assert_eq!(w.days[0].now_index, -1);
        assert_eq!(now_label(NOW, &|_| 8 * 3600), "20:00 GMT+8");
    }

    #[test]
    fn anilist_off_hides_its_times() {
        assert!(week(&inputs(false), 0, &utc)
            .days
            .iter()
            .all(|d| d.cards.is_empty()));
    }

    #[test]
    fn panel_has_a_row_per_feed_and_offers_auto_follow() {
        let mut i = inputs(true);
        i.caches = vec![("f1".to_owned(), vec![release(1)])];
        let entries = week_entries(&i, 0, &utc);
        let out = panel(&i, &entries[0], &utc);
        assert!(!out.future && !out.show_auto);
        assert!(out.rows[0].release.contains("Tsuki - 01"));
        assert_eq!(out.rows[0].name, "one.example");
        let next = panel(&i, &entries[1], &utc);
        assert!(next.future && next.show_auto);
        assert!(next.rows[0].release.is_empty());
        let plan = follow_plan(&i, &out, &out.rows[0].release);
        assert_eq!(plan.show, "Tsuki");
        assert!(plan.extra.aliases.contains(&"Moon".to_owned()));
    }

    #[test]
    fn list_edits_are_saved() {
        let (store, dir) = temp_store("edits");
        add_show(&store, &show(7, "Moon")).unwrap();
        add_show(&store, &show(7, "Moon")).unwrap();
        set_auto_follow(&store, 7, true).unwrap();
        let watch = store.load_calendar_watch().unwrap();
        assert_eq!(watch.shows.len(), 1);
        assert!(watch.shows[0].auto_follow && !watch.anilist_enabled);
        assert_eq!(watch.shows[0].service.as_deref(), Some("Crunchyroll"));
        remove_show(&store, 7, None).unwrap();
        assert!(store.load_calendar_watch().unwrap().shows.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_follow_takes_the_released_episode_and_later() {
        let (store, dir) = temp_store("auto");
        store.add_feed(&feed()).unwrap();
        store
            .save_entry_cache("f1", &[release(3), release(4)])
            .unwrap();
        add_show(&store, &show(7, "Moon")).unwrap();
        assert!(auto_follow(&store, NOW).0.is_empty(), "box not ticked");
        set_auto_follow(&store, 7, true).unwrap();
        let (notices, problems) = auto_follow(&store, NOW);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(notices.len(), 1);
        let series = store.load_series().unwrap().remove(0);
        assert!(series.monitored);
        assert!(series.aliases.contains(&"Moon".to_owned()));
        assert_eq!(series.follow_start, FollowStart::FromEpisode);
        let queued: Vec<&str> = series
            .follow_queue
            .iter()
            .map(|p| p.title.as_str())
            .collect();
        assert_eq!(queued, ["[Grp] Tsuki - 04 [1080p].mkv"]);
        let watched = store.load_calendar_watch().unwrap().shows.remove(0);
        assert_eq!(watched.series_id.as_deref(), Some(series.id.as_str()));
        assert!(!watched.auto_follow);
        // Removing it unfollows and drops it, keeping the series.
        remove_show(&store, 7, Some(&series.id)).unwrap();
        assert!(!store.load_series().unwrap()[0].monitored);
        assert!(store.load_calendar_watch().unwrap().shows.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// US Pacific time around the two clock changes of 2026.
    fn pacific(t: u64) -> i64 {
        let spring = NOW - 291 * DAY - 2 * 3600; // Mar 8, 10:00 UTC
        let autumn = NOW - 53 * DAY - 3 * 3600; // Nov 1, 09:00 UTC
        let summer = (spring..autumn).contains(&t);
        (if summer { -7 } else { -8 }) * 3600
    }

    #[test]
    fn weeks_meet_exactly_across_clock_changes() {
        for now in [NOW, NOW - 53 * DAY, NOW - 291 * DAY, NOW - 200 * DAY] {
            for offset in -60..60 {
                let (start, end) = week_bounds(now, offset, &pacific);
                assert_eq!(end, week_bounds(now, offset + 1, &pacific).0);
                assert_eq!(clock(start, &pacific), "00:00");
                assert_eq!((local_day(start, &pacific) + 4) % 7, 0);
            }
            let (start, end) = week_bounds(now, 0, &pacific);
            assert!((start..end).contains(&now));
        }
        // The week of the change is an hour longer (Nov) or shorter (Mar).
        let len = |now| {
            let (start, end) = week_bounds(now, 0, &pacific);
            end - start
        };
        assert_eq!(len(NOW - 50 * DAY), WEEK + 3600);
        assert_eq!(len(NOW - 288 * DAY), WEEK - 3600);
    }

    #[test]
    fn next_week_is_the_next_one_late_on_saturday_before_a_clock_change() {
        // Sat Mar 7 2026, 23:30 in winter time: 00:30 Sunday by summer time.
        let now = NOW - 291 * DAY - 4 * 3600 - 1800;
        assert_eq!(clock(now, &pacific), "23:30");
        let i = Inputs {
            now,
            ..Default::default()
        };
        assert_eq!(week(&i, 0, &pacific).range, "Mar 1 to Mar 7, 2026");
        assert_eq!(week(&i, 1, &pacific).range, "Mar 8 to Mar 14, 2026");
    }

    fn named(title: &str, time: u64) -> CachedEntry {
        CachedEntry {
            title: title.to_owned(),
            link: format!("magnet:?xt={title}"),
            time,
            key: title.to_owned(),
        }
    }

    /// Run auto-follow for "Moon"/"Tsuki" and return the followed series.
    fn auto(tag: &str, entries: &[CachedEntry], airing: &[(u32, u64)]) -> Option<Series> {
        auto_show(tag, "Moon", entries, airing)
    }

    fn auto_titled(tag: &str, title: &str, entries: &[CachedEntry]) -> Option<Series> {
        auto_show(tag, title, entries, &[])
    }

    fn auto_show(
        tag: &str,
        title: &str,
        entries: &[CachedEntry],
        airing: &[(u32, u64)],
    ) -> Option<Series> {
        let (store, dir) = temp_store(tag);
        store.add_feed(&feed()).unwrap();
        store.save_entry_cache("f1", entries).unwrap();
        add_show(&store, &show(7, title)).unwrap();
        set_auto_follow(&store, 7, true).unwrap();
        let episodes = airing
            .iter()
            .map(|&(episode, air_unix)| AiringEpisode {
                anilist_id: 7,
                episode,
                air_unix,
            })
            .collect();
        store
            .save_calendar_cache(&CalendarCache {
                episodes,
                ..Default::default()
            })
            .unwrap();
        let (_, problems) = auto_follow(&store, NOW);
        assert!(problems.is_empty(), "{problems:?}");
        let found = store.load_series().unwrap().pop();
        let _ = std::fs::remove_dir_all(dir);
        found
    }

    #[test]
    fn auto_follow_finds_a_later_season_that_releases_number() {
        let s = auto_titled(
            "sequel",
            "Tsuki 2nd Season",
            &[
                named("[Grp] Tsuki S02E02 [1080p].mkv", NOW - 3600),
                // Season 1, and a number that could be either.
                named("[Grp] Tsuki S01E12 [1080p].mkv", NOW - 7200),
                named("[Grp] Tsuki - 14 [1080p].mkv", NOW - 7200),
            ],
        )
        .unwrap();
        assert_eq!(s.title, "Tsuki");
        assert_eq!(s.follow_from, Some((2, 2)));
    }

    #[test]
    fn auto_follow_does_not_jump_to_another_season_in_the_feed() {
        // Same name, absolute numbers for this show and a second season.
        let s = auto(
            "season",
            &[
                named("[Grp] Tsuki - 03 [1080p].mkv", NOW - 3600),
                named("[Grp] Tsuki S02E05 [1080p].mkv", NOW - 7200),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(s.follow_from, Some((0, 3)));
        let queued: Vec<&str> = s.follow_queue.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(queued, ["[Grp] Tsuki - 03 [1080p].mkv"]);
    }

    #[test]
    fn auto_follow_ignores_an_older_run_of_the_same_name() {
        let old = named("[Grp] Tsuki - 24 [1080p].mkv", NOW - 60 * DAY);
        // Episode 1 airs tomorrow or later: 24 belongs to something else.
        assert!(auto("old1", std::slice::from_ref(&old), &[(1, NOW + 9 * DAY)]).is_none());
        assert!(auto("old2", std::slice::from_ref(&old), &[]).is_none());
        // An old episode 1, while the new one has just aired.
        let first = named("[Grp] Tsuki - 01 [1080p].mkv", NOW - 60 * DAY);
        assert!(auto("old3", &[first], &[(1, NOW - DAY)]).is_none());
        // The awaited episode itself, and one past an outdated schedule.
        let fresh = named("[Grp] Tsuki - 02 [1080p].mkv", NOW - 60);
        for known in [(2, NOW - 3600), (1, NOW - 7 * DAY)] {
            let s = auto("new", &[old.clone(), fresh.clone()], &[known]).unwrap();
            assert_eq!(s.follow_from, Some((0, 2)));
        }
    }

    #[test]
    fn auto_follow_keeps_the_feeds_of_a_show_followed_before() {
        let (store, dir) = temp_store("refollow");
        store.add_feed(&feed()).unwrap();
        store.save_entry_cache("f1", &[release(4)]).unwrap();
        let mut s = Series::new(&crate::store::series_id_for("Tsuki"), "Tsuki");
        s.exact = true;
        s.monitored = false;
        s.feed_urls = vec!["https://two.example/rss".to_owned()];
        store.upsert_series(&s).unwrap();
        add_show(&store, &show(7, "Moon")).unwrap();
        set_auto_follow(&store, 7, true).unwrap();
        auto_follow(&store, NOW);
        let list = store.load_series().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].monitored);
        assert_eq!(
            list[0].feed_urls,
            ["https://two.example/rss", "https://one.example/rss"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn substring_shows_do_not_take_anilist_names() {
        let (store, dir) = temp_store("loose");
        store.add_feed(&feed()).unwrap();
        let s = Series::new("loose", "Tsuki"); // not exact
        store.upsert_series(&s).unwrap();
        let mut i = inputs(true);
        i.series = vec![s];
        let e = week_entries(&i, 0, &utc).remove(0);
        let plan = follow_plan(&i, &panel(&i, &e, &utc), "[Grp] Tsuki - 01 [1080p].mkv");
        assert!(plan.extra.aliases.contains(&"Moon".to_owned()));
        commands::confirm_follow_with(
            &store,
            "f1",
            &plan.show,
            "",
            &FollowOptions::default(),
            NOW,
            &plan.extra,
        )
        .unwrap();
        let s = store.load_series().unwrap().remove(0);
        assert!(!crate::series::title_matches_series(
            &s,
            "[Grp] Sailor Moon - 05 [1080p].mkv"
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn switching_feeds_keeps_the_starting_point_and_says_what_is_dropped() {
        let mut i = inputs(true);
        let mut s = Series::new("tsuki", "Tsuki");
        s.exact = true;
        s.feed_urls = vec!["https://two.example/rss".to_owned()];
        s.follow_start = FollowStart::FromEpisode;
        s.follow_from = Some((1, 10));
        i.series = vec![s];
        let mut plan = plan_for(None, Some(&i.series[0]), "Tsuki", "");
        let start = |i: &Inputs, plan: &FollowPlan| dialog_start(i, plan);
        assert_eq!(
            start(&i, &plan),
            (FollowStart::FromEpisode, "S01E10".into())
        );
        i.series[0].follow_start = FollowStart::FutureOnly;
        i.series[0].follow_after = Some((0, 7));
        assert_eq!(start(&i, &plan), (FollowStart::FromEpisode, "8".into()));

        let (store, dir) = temp_store("switch");
        store.add_feed(&feed()).unwrap();
        store.upsert_series(&i.series[0]).unwrap();
        let summary = |plan: &FollowPlan| {
            commands::preview_follow_with(
                &store,
                "f1",
                &plan.show,
                "",
                &FollowOptions::default(),
                NOW,
                &plan.extra,
            )
            .unwrap()
            .summary()
        };
        assert!(summary(&plan).contains("other feeds are dropped"));
        plan.extra.only_this_feed = false;
        assert!(!summary(&plan).contains("dropped"));
        let _ = std::fs::remove_dir_all(dir);

        i.series[0].monitored = false;
        assert_eq!(
            start(&i, &plan),
            (FollowStart::AllCached, String::new()),
            "a new follow opens as usual"
        );
    }

    struct Fake(Cell<u32>);

    impl ScheduleSource for Fake {
        fn search_shows(&self, _: &str) -> Result<Vec<AnilistShow>, String> {
            unreachable!()
        }
        fn seasonal_shows(&self) -> Result<Vec<AnilistShow>, String> {
            self.0.set(self.0.get() + 1);
            Ok(Vec::new())
        }
        fn airing_in_range(&self, _: &[u64], _: u64, _: u64) -> Result<Vec<AiringEpisode>, String> {
            self.0.set(self.0.get() + 1);
            Ok(Vec::new())
        }
    }

    #[test]
    fn fetch_makes_no_request_when_off_and_batches_ids() {
        let fake = Fake(Cell::new(0));
        let ids: Vec<u64> = (1..=45).collect();
        assert!(fetch_schedule(&fake, &ids, NOW, &utc, &|| false).is_err());
        assert_eq!(fake.0.get(), 0);
        let cache = fetch_schedule(&fake, &ids, NOW, &utc, &|| true).unwrap();
        assert_eq!((fake.0.get(), cache.fetched_at), (4, NOW));
    }

    #[test]
    fn posters_only_from_anilist_https_and_only_images() {
        assert!(anilist::is_anilist_url("https://s4.anilist.co/a.jpg"));
        for bad in [
            "http://s4.anilist.co/a.jpg",
            "https://anilist.co.evil.example/a.jpg",
            "https://evilanilist.co/a.jpg",
            "https://x@s4.anilist.co/a.jpg",
            "file:///etc/passwd",
        ] {
            assert!(!anilist::is_anilist_url(bad), "{bad}");
        }
        let (_, dir) = temp_store("poster");
        assert!(save_poster(&dir, 1, b"<html>").is_err());
        save_poster(&dir, 1, &[0xFF, 0xD8, 0xFF, 0]).unwrap();
        assert!(poster_file(&dir, 1).unwrap().ends_with("1.jpg"));
        let mut watch = inputs(true).watch;
        watch.shows[0].anilist_id = 2;
        watch.shows[0].poster_url = Some("https://s4.anilist.co/a.jpg".to_owned());
        assert_eq!(missing_posters(&dir, &watch).len(), 1);
        watch.anilist_enabled = false;
        assert!(missing_posters(&dir, &watch).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
