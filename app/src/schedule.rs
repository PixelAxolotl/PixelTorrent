//! Airing calendar assembly: merges schedule-source episodes with cached
//! feed items, followed series, download history and job states into one
//! `CalendarEntry` per (show, episode). Pure: no I/O, no clock reads, no
//! locks. The caller snapshots its data and passes `now` and the local
//! UTC offset in.

use crate::calendar_model::{AiringEpisode, CalendarEntry, EntryState, FeedRelease, WatchedShow};
use crate::history::EpisodeHistory;
use crate::missing::{episode_coverage, EpisodeCoverage, JobSnap};
use crate::release;
use crate::series::{episode_key, fold_title, title_matches_series, Series};
use crate::store::CachedEntry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

const HOUR: u64 = 3600;
const DAY: u64 = 86_400;
const WEEK: u64 = 7 * DAY;
/// Items closer together than this are a backlog dump, not an airing.
const DUMP_GAP: u64 = 6 * HOUR;
/// A longer silence between episodes starts a new run (a new season).
const RUN_GAP: u64 = 10 * WEEK;
/// Predicted dates that may pass with nothing before predicting stops.
const MAX_MISSES: u64 = 3;

/// Cached items of one feed.
#[derive(Debug, Clone)]
pub struct FeedItems<'a> {
    pub feed_id: &'a str,
    pub feed_name: &'a str,
    /// Feed address, compared with a followed series' `feed_urls`.
    pub feed_url: &'a str,
    pub entries: &'a [CachedEntry],
}

/// Everything `build_week` reads. All times are Unix seconds (UTC).
#[derive(Debug, Clone)]
pub struct WeekInput<'a> {
    pub week_start_unix: u64,
    pub week_end_unix: u64,
    pub now_unix: u64,
    /// Seconds east of UTC for the local zone (used by the rhythm
    /// fallback to find the usual weekday and time).
    pub tz_offset_secs: i64,
    pub watched: &'a [WatchedShow],
    pub airing: &'a [AiringEpisode],
    pub series: &'a [Series],
    pub feeds: &'a [FeedItems<'a>],
    pub history: &'a EpisodeHistory,
    pub jobs: &'a [JobSnap],
}

/// Season (`None` is absolute numbering) and episode of a single-episode
/// release of this show, matched by title and aliases exactly as the
/// calendar matches it.
pub fn matches_show(
    title: &str,
    aliases: &[String],
    series: Option<&Series>,
    release_title: &str,
) -> Option<(Option<u32>, u32)> {
    ShowCtx::new(title, aliases, series).single_episode(release_title)
}

/// A followed show only takes releases from its own feeds; an empty list
/// (and a show not followed) means every feed.
fn uses_feed(ctx: &ShowCtx, url: &str) -> bool {
    match ctx.series {
        Some(s) if ctx.followed && !s.feed_urls.is_empty() => s.feed_urls.iter().any(|u| u == url),
        _ => true,
    }
}

/// One calendar entry per (show, episode) whose air time is inside the
/// week, sorted by air time. See the module docs for the rules.
pub fn build_week(input: &WeekInput) -> Vec<CalendarEntry> {
    let in_week = |t: u64| t >= input.week_start_unix && t < input.week_end_unix;
    let mut out = Vec::new();
    let mut linked_series: BTreeSet<&str> = BTreeSet::new();

    for show in input.watched {
        let series = show
            .series_id
            .as_deref()
            .and_then(|id| input.series.iter().find(|s| s.id == id));
        if let Some(s) = series {
            linked_series.insert(s.id.as_str());
        }
        let ctx = ShowCtx::new(show.title.as_str(), &show.aliases, series);
        let mut known = false;
        for ep in input
            .airing
            .iter()
            .filter(|e| e.anilist_id == show.anilist_id)
        {
            known = true;
            if in_week(ep.air_unix) {
                out.push(make_entry(
                    input,
                    &ctx,
                    show,
                    ep.episode,
                    ep.air_unix,
                    false,
                ));
            }
        }
        if !known && ctx.followed {
            rhythm_entries(input, &ctx, show.anilist_id, show.service.clone(), &mut out);
        }
    }
    for series in input.series {
        if series.monitored && !linked_series.contains(series.id.as_str()) {
            let ctx = ShowCtx::new(series.title.as_str(), &[], Some(series));
            rhythm_entries(input, &ctx, 0, None, &mut out);
        }
    }
    out.retain(|e| in_week(e.air_unix));
    out.sort_by(|a, b| (a.air_unix, &a.title, a.episode).cmp(&(b.air_unix, &b.title, b.episode)));
    out
}

/// What the calendar needs of a release title. Parsing is slow and every
/// redraw asks about every cached item for every show, so results are kept.
struct ParsedTitle {
    /// The names `title_matches_series` compares for an exact match.
    name: Option<String>,
    stem: String,
    /// Set only for a single-episode release.
    single: Option<(Option<u32>, u32)>,
}

const PARSED_CAP: usize = 50_000;

fn parsed_title(title: &str) -> Arc<ParsedTitle> {
    static PARSED: Mutex<Option<HashMap<String, Arc<ParsedTitle>>>> = Mutex::new(None);
    let mut guard = PARSED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(found) = map.get(title) {
        return found.clone();
    }
    let parsed = release::parse(title);
    let one = !parsed.batch && parsed.pack_seasons.is_empty() && parsed.season_episodes.len() == 1;
    let entry = Arc::new(ParsedTitle {
        name: parsed.title.map(|t| fold_title(&t)),
        stem: fold_title(&crate::following::stem(title)),
        single: one.then(|| parsed.season_episodes[0]),
    });
    if map.len() >= PARSED_CAP {
        map.clear();
    }
    map.insert(title.to_owned(), entry.clone());
    entry
}

/// The name without its season marker, and the season, of a title such as
/// "Show 2nd Season", "Show Season 3" or "Show II". `None` when the title says
/// nothing about a later season. A marker followed by more words is only read
/// before a subtitle, so "Season 3 Part 2" (numbered on from part 1) is not.
pub(crate) fn sequel_of(title: &str) -> Option<(String, u32)> {
    let words: Vec<String> = title.split_whitespace().map(str::to_lowercase).collect();
    let bare = |i: usize| words.get(i).map(|w| w.trim_end_matches(':'));
    let ordinal = |w: &str| {
        const WORDS: [&str; 5] = ["second", "third", "fourth", "fifth", "sixth"];
        let spelled = WORDS.iter().position(|o| *o == w).map(|i| i as u32 + 2);
        let number = ["nd", "rd", "th"]
            .iter()
            .find_map(|suffix| w.strip_suffix(suffix));
        spelled.or_else(|| number?.parse().ok())
    };
    // Not at the start: something has to be left as the name.
    (1..words.len()).find_map(|i| {
        let word = bare(i)?;
        let next = bare(i + 1);
        let (season, len) = if word == "season" {
            (next?.parse().ok()?, 2)
        } else if next == Some("season") {
            (ordinal(word)?, 2)
        } else if let Some(n) = word.strip_prefix('s') {
            (n.parse().ok()?, 1)
        } else {
            let roman = ["ii", "iii", "iv"].iter().position(|r| *r == word)?;
            (roman as u32 + 2, 1)
        };
        let end = i + len;
        let closes = end == words.len() || words[end - 1].ends_with(':');
        let name = fold_title(&words[..i].join(" "));
        (season >= 2 && closes && !name.is_empty()).then_some((name, season))
    })
}

/// Matching context for one show: every name it goes by, and the numbering
/// it currently airs under.
struct ShowCtx<'a> {
    title: String,
    series: Option<&'a Series>,
    /// Lowercase names, always compared whole: a short AniList synonym must
    /// not claim every title containing it, and "Show" never claims
    /// "Show 2nd Season".
    names: BTreeSet<String>,
    followed: bool,
    /// For a later season: what a release may call the show when it gives the
    /// season as a number (`Show S02E03` for "Show 2nd Season").
    sequels: BTreeSet<(String, u32)>,
    /// Seasons a feed item may name: `None` is absolute numbering. Any
    /// other season is not matched (unsure).
    seasons: Vec<Option<u32>>,
}

impl<'a> ShowCtx<'a> {
    fn new(title: &str, aliases: &[String], series: Option<&'a Series>) -> Self {
        let mut names: BTreeSet<String> = std::iter::once(title)
            .chain(aliases.iter().map(String::as_str))
            .map(fold_title)
            .collect();
        if let Some(s) = series {
            names.extend(
                std::iter::once(&s.title)
                    .chain(&s.aliases)
                    .map(|n| fold_title(n)),
            );
        }
        names.remove("");
        let sequels: BTreeSet<(String, u32)> = std::iter::once(title)
            .chain(aliases.iter().map(String::as_str))
            .filter_map(sequel_of)
            .collect();
        let seasons = match series.and_then(|s| s.last_episode) {
            Some((Some(s), _)) => vec![Some(s)],
            Some((None, _)) => vec![None],
            // A later season's releases do not say season 1.
            None => match sequels.first() {
                Some((_, season)) => vec![None, Some(*season)],
                None => vec![None, Some(1)],
            },
        };
        Self {
            title: title.to_owned(),
            series,
            names,
            followed: series.is_some_and(|s| s.monitored),
            sequels,
            seasons,
        }
    }

    /// Whether a release named `name` is of this later season.
    fn later(&self, name: &str, season: Option<u32>) -> bool {
        if let Some(season) = season {
            return self.sequels.contains(&(name.to_owned(), season));
        }
        // The season in words stays in the name; the parser drops the word
        // "Season" from "Show 2nd Season".
        [name.to_owned(), format!("{name} season")]
            .iter()
            .filter_map(|n| sequel_of(n))
            .any(|found| self.sequels.contains(&found))
    }

    /// Season and episode of a single-episode release of this show.
    fn single_episode(&self, title: &str) -> Option<(Option<u32>, u32)> {
        let parsed = parsed_title(title);
        let pair = parsed.single?;
        if parsed.name.as_ref().is_some_and(|n| self.later(n, pair.0)) {
            return Some(pair);
        }
        let named = parsed.name.as_ref().is_some_and(|n| self.names.contains(n))
            || self.names.contains(&parsed.stem)
            // A series that matches by substring keeps doing so, but only
            // with its own names.
            || self
                .series
                .is_some_and(|s| !s.exact && title_matches_series(s, title));
        if !named {
            return None;
        }
        self.seasons.contains(&pair.0).then_some(pair)
    }
}

fn make_entry(
    input: &WeekInput,
    ctx: &ShowCtx,
    show: &WatchedShow,
    episode: u32,
    air_unix: u64,
    estimated: bool,
) -> CalendarEntry {
    let feeds = feeds_for(input, ctx, episode);
    let state = entry_state(input, ctx, episode, air_unix, &feeds);
    CalendarEntry {
        anilist_id: show.anilist_id,
        series_id: ctx.series.map(|s| s.id.clone()),
        title: ctx.title.clone(),
        episode,
        air_unix,
        estimated,
        service: show.service.clone(),
        followed: ctx.followed,
        state,
        feeds,
    }
}

/// One `FeedRelease` per feed: that feed's earliest item for the episode.
fn feeds_for(input: &WeekInput, ctx: &ShowCtx, episode: u32) -> Vec<FeedRelease> {
    let mut out = Vec::new();
    for feed in input.feeds {
        let best = feed
            .entries
            .iter()
            .filter(|e| {
                ctx.single_episode(&e.title)
                    .is_some_and(|(_, ep)| ep == episode)
            })
            .min_by(|a, b| (a.time, &a.title).cmp(&(b.time, &b.title)));
        if let Some(e) = best {
            out.push(FeedRelease {
                feed_id: feed.feed_id.to_owned(),
                feed_name: feed.feed_name.to_owned(),
                title: e.title.clone(),
                link: e.link.clone(),
                time: e.time,
            });
        }
    }
    out
}

fn entry_state(
    input: &WeekInput,
    ctx: &ShowCtx,
    episode: u32,
    air_unix: u64,
    feeds: &[FeedRelease],
) -> EntryState {
    if air_unix > input.now_unix {
        return EntryState::Upcoming;
    }
    // `entry.feeds` lists every feed carrying the episode (so the user can
    // switch); the state only counts the feeds this show downloads from.
    let mine: Vec<&FeedRelease> = feeds
        .iter()
        .filter(|r| {
            input
                .feeds
                .iter()
                .any(|f| f.feed_id == r.feed_id && uses_feed(ctx, f.feed_url))
        })
        .collect();
    if let (true, Some(series)) = (ctx.followed, ctx.series) {
        // Every key this episode may be stored under; the strongest
        // coverage wins.
        let mut keys: BTreeSet<String> = ctx
            .seasons
            .iter()
            .map(|s| episode_key(*s, episode))
            .collect();
        for f in &mine {
            if let Some((s, ep)) = ctx.single_episode(&f.title) {
                keys.insert(episode_key(s, ep));
            }
        }
        let mut best = EpisodeCoverage::NotDownloaded;
        for key in &keys {
            match episode_coverage(series, &input.history.records, input.jobs, key) {
                EpisodeCoverage::Downloaded => return EntryState::Done,
                EpisodeCoverage::InProgress => best = EpisodeCoverage::InProgress,
                EpisodeCoverage::Held if best != EpisodeCoverage::InProgress => {
                    best = EpisodeCoverage::Held
                }
                _ => {}
            }
        }
        return match best {
            EpisodeCoverage::InProgress => EntryState::Downloading,
            EpisodeCoverage::Held => EntryState::Held,
            _ if mine.is_empty() => EntryState::Aired,
            _ => EntryState::Held,
        };
    }
    if feeds.is_empty() {
        EntryState::Aired
    } else {
        EntryState::InFeeds
    }
}

/// Local (weekday, seconds into the day) of a Unix time. Sunday = 0.
fn local_slot(t: u64, tz: i64) -> (i64, i64) {
    let local = t as i64 + tz;
    let day = local.div_euclid(86_400);
    ((day + 4).rem_euclid(7), local.rem_euclid(86_400))
}

/// Predict the next episodes of a followed show the schedule source knows
/// nothing about, from its recent feed rhythm. Pushes estimated entries
/// (not yet filtered to the week).
fn rhythm_entries(
    input: &WeekInput,
    ctx: &ShowCtx,
    anilist_id: u64,
    service: Option<String>,
    out: &mut Vec<CalendarEntry>,
) {
    if !ctx.followed {
        return;
    }
    // Earliest feed time per single episode, grouped by season.
    let mut firsts: BTreeMap<(Option<u32>, u32), u64> = BTreeMap::new();
    for feed in input.feeds.iter().filter(|f| uses_feed(ctx, f.feed_url)) {
        for e in feed.entries {
            if let Some(pair) = ctx.single_episode(&e.title) {
                let slot = firsts.entry(pair).or_insert(e.time);
                *slot = (*slot).min(e.time);
            }
        }
    }
    // Backlog dumps: drop any episode within 6h of another one.
    let mut items: Vec<((Option<u32>, u32), u64)> = firsts.into_iter().collect();
    items.sort_by_key(|(_, t)| *t);
    let keep: Vec<bool> = (0..items.len())
        .map(|i| {
            let near = |j: usize| items[i].1.abs_diff(items[j].1) < DUMP_GAP;
            !(i > 0 && near(i - 1) || i + 1 < items.len() && near(i + 1))
        })
        .collect();
    let items: Vec<_> = items
        .into_iter()
        .zip(keep)
        .filter_map(|(it, k)| k.then_some(it))
        .collect();
    // Latest run of one season's numbering.
    let Some(last_season) = items.last().map(|((s, _), _)| *s) else {
        return;
    };
    let items: Vec<_> = items
        .into_iter()
        .filter(|((s, _), _)| *s == last_season)
        .collect();
    let mut start = 0;
    for i in 1..items.len() {
        if items[i].1 - items[i - 1].1 > RUN_GAP {
            start = i;
        }
    }
    let run = &items[start..];
    if run.len() < 3 {
        return;
    }
    let weekly_gaps = run
        .windows(2)
        .filter(|w| (6 * DAY..=8 * DAY).contains(&(w[1].1 - w[0].1)))
        .count();
    if weekly_gaps < 2 {
        return;
    }
    // Usual local weekday and hour; the time is the median of that bucket.
    let mut buckets: BTreeMap<(i64, i64), Vec<i64>> = BTreeMap::new();
    for (_, t) in run {
        let (wd, tod) = local_slot(*t, input.tz_offset_secs);
        buckets.entry((wd, tod / 3600)).or_default().push(tod);
    }
    let latest_bucket = {
        let (wd, tod) = local_slot(run[run.len() - 1].1, input.tz_offset_secs);
        (wd, tod / 3600)
    };
    let (modal, tods) = buckets
        .iter()
        .max_by_key(|(k, v)| (v.len(), **k == latest_bucket))
        .map(|(k, v)| (*k, v.clone()))
        .expect("run is not empty");
    let mut tods = tods;
    tods.sort_unstable();
    let tod = tods[tods.len() / 2];

    let (_, last_time) = run[run.len() - 1];
    let last_ep = run.iter().map(|((_, e), _)| *e).max().unwrap_or(0);
    let predicted = |k: u64| -> u64 {
        let base = (last_time + k * WEEK) as i64 + input.tz_offset_secs;
        let day = base.div_euclid(86_400);
        let wd = (day + 4).rem_euclid(7);
        let shift = (modal.0 - wd + 3).rem_euclid(7) - 3;
        ((day + shift) * 86_400 + tod - input.tz_offset_secs).max(0) as u64
    };
    if predicted(MAX_MISSES) <= input.now_unix {
        return; // three predicted dates came and went: stop
    }
    for k in 1..=MAX_MISSES {
        let air = predicted(k);
        let episode = last_ep.saturating_add(k as u32);
        let feeds = Vec::new();
        let state = entry_state(input, ctx, episode, air, &feeds);
        out.push(CalendarEntry {
            anilist_id,
            series_id: ctx.series.map(|s| s.id.clone()),
            title: ctx.title.clone(),
            episode,
            air_unix: air,
            estimated: true,
            service: service.clone(),
            followed: true,
            state,
            feeds,
        });
    }
}

#[cfg(test)]
mod sequel_tests {
    use super::*;

    #[test]
    fn a_later_season_is_read_from_the_name() {
        let found = |t| sequel_of(t).map(|(n, s)| format!("{n} {s}"));
        for (title, want) in [
            ("Show 2nd Season", "show 2"),
            ("Show Third Season", "show 3"),
            ("Show: Season 4", "show 4"),
            ("Show Season 2: The Arc", "show 2"),
            ("Show S3", "show 3"),
            ("Mushoku Tensei II", "mushoku tensei 2"),
            ("Overlord IV", "overlord 4"),
        ] {
            assert_eq!(found(title).as_deref(), Some(want), "{title}");
        }
        for title in [
            "Show",
            "Show Season 1",
            "Season 2",
            "Show Season 3 Part 2",
            "Kaiju No. 8",
            "Mob Psycho 100",
            "Final Season",
            "Show V",
        ] {
            assert_eq!(found(title), None, "{title}");
        }
    }

    #[test]
    fn a_later_season_takes_its_number_from_releases_under_the_plain_name() {
        let ctx = ShowCtx::new("Show 2nd Season", &[], None);
        let single = |t| ctx.single_episode(t);
        assert_eq!(single("[G] Show S02E03 [1080p]"), Some((Some(2), 3)));
        assert_eq!(single("[G] Show 2nd Season - 03 [1080p]"), Some((None, 3)));
        assert_eq!(single("[G] Show Season 2 - 03 [1080p]"), Some((None, 3)));
        assert_eq!(single("[G] Show Season 3 - 03 [1080p]"), None);
        assert_eq!(single("[G] Show S01E03 [1080p]"), None);
        assert_eq!(single("[G] Show S03E03 [1080p]"), None);
        // Season 1, or numbered on from it: not sure.
        assert_eq!(single("[G] Show - 03 [1080p]"), None);
    }
}
