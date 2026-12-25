use pixeltorrent::calendar_model::{AiringEpisode, EntryState, WatchedShow};
use pixeltorrent::history::{EpisodeHistory, EpisodeRecord};
use pixeltorrent::missing::{JobSnap, JobSnapState};
use pixeltorrent::schedule::{build_week, FeedItems, WeekInput};
use pixeltorrent::series::{EpisodeState, Series};
use pixeltorrent::store::CachedEntry;

const DAY: u64 = 86_400;
const WEEK: u64 = 7 * DAY;
/// A Friday 15:00 UTC (day 20000 since the epoch).
const T0: u64 = 20_000 * DAY + 15 * 3600;

fn item(title: &str, time: u64) -> CachedEntry {
    CachedEntry {
        title: title.to_owned(),
        link: format!("magnet:?{time}"),
        time,
        key: format!("{title}{time}"),
    }
}

fn ep_item(show: &str, ep: u32, time: u64) -> CachedEntry {
    item(&format!("[Grp] {show} - {ep:02} [1080p].mkv"), time)
}

fn watched(id: u64, title: &str, series_id: Option<&str>) -> WatchedShow {
    WatchedShow {
        anilist_id: id,
        title: title.to_owned(),
        aliases: Vec::new(),
        auto_follow: false,
        series_id: series_id.map(str::to_owned),
        service: None,
        poster_url: None,
    }
}

struct Fixture {
    watched: Vec<WatchedShow>,
    airing: Vec<AiringEpisode>,
    series: Vec<Series>,
    entries: Vec<CachedEntry>,
    history: EpisodeHistory,
    jobs: Vec<JobSnap>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            watched: vec![],
            airing: vec![],
            series: vec![],
            entries: vec![],
            history: EpisodeHistory::default(),
            jobs: vec![],
        }
    }

    fn week(&self, start: u64, now: u64) -> Vec<pixeltorrent::calendar_model::CalendarEntry> {
        let feeds = [FeedItems {
            feed_id: "f1",
            feed_name: "Feed One",
            feed_url: "https://one.example/rss",
            entries: &self.entries,
        }];
        build_week(&WeekInput {
            week_start_unix: start,
            week_end_unix: start + WEEK,
            now_unix: now,
            tz_offset_secs: 0,
            watched: &self.watched,
            airing: &self.airing,
            series: &self.series,
            feeds: &feeds,
            history: &self.history,
            jobs: &self.jobs,
        })
    }
}

fn airing(id: u64, episode: u32, air_unix: u64) -> AiringEpisode {
    AiringEpisode {
        anilist_id: id,
        episode,
        air_unix,
    }
}

#[test]
fn state_transitions() {
    let mut f = Fixture::new();
    f.watched.push(watched(1, "Moon Show", None));
    f.airing.push(airing(1, 3, T0));
    // Not aired yet.
    assert_eq!(f.week(T0 - DAY, T0 - 1)[0].state, EntryState::Upcoming);
    // Aired, no feed.
    assert_eq!(f.week(T0 - DAY, T0 + 60)[0].state, EntryState::Aired);
    // In a feed, not followed.
    f.entries.push(ep_item("Moon Show", 3, T0 + 600));
    f.entries.push(ep_item("Moon Show", 3, T0 + 900));
    let e = &f.week(T0 - DAY, T0 + 3600)[0];
    assert_eq!(e.state, EntryState::InFeeds);
    assert_eq!(e.feeds.len(), 1);
    assert_eq!(e.feeds[0].time, T0 + 600);
    assert!(!e.followed);
    // Followed, held (no job, no history).
    let mut s = Series::new("moon", "Moon Show");
    s.episodes.insert("E03".into(), EpisodeState::default());
    f.series.push(s);
    f.watched[0].series_id = Some("moon".into());
    let e = &f.week(T0 - DAY, T0 + 3600)[0];
    assert!(e.followed);
    assert_eq!(e.state, EntryState::Held);
    // Downloading: a live job.
    f.series[0].episodes.insert(
        "E03".into(),
        EpisodeState {
            job_id: "j1".into(),
            ..Default::default()
        },
    );
    f.jobs.push(JobSnap {
        id: "j1".into(),
        state: JobSnapState::Active,
        error: None,
    });
    assert_eq!(
        f.week(T0 - DAY, T0 + 3600)[0].state,
        EntryState::Downloading
    );
    // Done: a completed record.
    f.history.records.push(EpisodeRecord {
        series_id: "moon".into(),
        episode_keys: vec!["E03".into()],
        job_id: "j1".into(),
        completed_at: Some(T0 + 1800),
        ..Default::default()
    });
    assert_eq!(f.week(T0 - DAY, T0 + 3600)[0].state, EntryState::Done);
}

#[test]
fn feed_match_by_alias() {
    let mut f = Fixture::new();
    let mut w = watched(7, "Tsuki no Hanashi", None);
    w.aliases.push("Moon Story".into());
    f.watched.push(w);
    f.airing.push(airing(7, 2, T0));
    f.entries.push(ep_item("Moon Story", 2, T0 + 100));
    f.entries.push(ep_item("Moon Story", 1, T0 + 200));
    f.entries.push(ep_item("Other Show", 2, T0 + 300));
    let e = &f.week(T0 - DAY, T0 + DAY)[0];
    assert_eq!(e.feeds.len(), 1);
    assert!(e.feeds[0].title.contains("Moon Story - 02"));
}

#[test]
fn unsure_numbering_is_not_matched() {
    let mut f = Fixture::new();
    f.watched.push(watched(1, "Moon Show", None));
    f.airing.push(airing(1, 3, T0));
    // Season 3 of an unknown numbering, a pack, and a batch.
    f.entries
        .push(item("[Grp] Moon Show S03E03 [1080p].mkv", T0 + 10));
    f.entries
        .push(item("[Grp] Moon Show S01 Complete [1080p]", T0 + 20));
    f.entries
        .push(item("[Grp] Moon Show - 01-12 [BD 1080p]", T0 + 30));
    let e = &f.week(T0 - DAY, T0 + DAY)[0];
    assert!(e.feeds.is_empty());
    assert_eq!(e.state, EntryState::Aired);
    // Short names do not claim longer ones.
    f.entries
        .push(item("[Grp] Moon Show 2nd Season - 03", T0 + 40));
    assert!(f.week(T0 - DAY, T0 + DAY)[0].feeds.is_empty());
}

fn followed_with_weekly_feed(weeks: &[(u32, u64)]) -> Fixture {
    let mut f = Fixture::new();
    f.series.push(Series::new("moon", "Moon Show"));
    for (ep, t) in weeks {
        f.entries.push(ep_item("Moon Show", *ep, *t));
    }
    f
}

#[test]
fn rhythm_with_skipped_week_and_dump_ignored() {
    // Backlog dump of eps 1-4 one hour apart long ago, then a weekly run
    // with a skipped week (14-day gap between eps 7 and 8).
    let dump = T0 - 30 * WEEK;
    let mut f = followed_with_weekly_feed(&[
        (1, dump),
        (2, dump + 600),
        (3, dump + 1200),
        (4, dump + 1800),
        (5, T0),
        (6, T0 + WEEK + 120),
        (7, T0 + 2 * WEEK - 60),
        (8, T0 + 4 * WEEK),
    ]);
    // Day-granular now: just after ep 8 was out, a week of predictions ahead.
    let now = T0 + 4 * WEEK + 3600;
    let next = f.week(T0 + 5 * WEEK - 2 * DAY, now);
    assert_eq!(next.len(), 1, "{next:?}");
    assert_eq!(next[0].episode, 9);
    assert!(next[0].estimated);
    assert_eq!(next[0].state, EntryState::Upcoming);
    assert_eq!(next[0].anilist_id, 0);
    // Same weekday, within the hour of the usual slot.
    assert!(next[0].air_unix.abs_diff(T0 + 5 * WEEK) < 3600);
    // The dump episodes never yield a rhythm of their own.
    f.entries.retain(|e| e.time < dump + 3600);
    assert!(f.week(T0 - 100 * WEEK, now).is_empty());
}

#[test]
fn rhythm_needs_two_weekly_gaps() {
    let f = followed_with_weekly_feed(&[(1, T0), (2, T0 + WEEK), (3, T0 + 3 * WEEK)]);
    assert!(f.week(T0 + 3 * WEEK, T0 + 3 * WEEK + 60).is_empty());
}

#[test]
fn rhythm_stops_after_three_misses() {
    let f = followed_with_weekly_feed(&[(1, T0), (2, T0 + WEEK), (3, T0 + 2 * WEEK)]);
    let last = T0 + 2 * WEEK;
    // Two predicted dates passed: still predicting.
    let now = last + 2 * WEEK + DAY;
    assert!(!f.week(last + 2 * WEEK - DAY, now).is_empty());
    // Third passed too: nothing, in any week.
    let now = last + 3 * WEEK + DAY;
    for k in 0..5 {
        assert!(f.week(last + k * WEEK - DAY, now).is_empty());
    }
}

#[test]
fn rhythm_never_for_known_schedule_or_unfollowed() {
    let mut f = followed_with_weekly_feed(&[(1, T0), (2, T0 + WEEK), (3, T0 + 2 * WEEK)]);
    f.watched.push(watched(9, "Moon Show", Some("moon")));
    f.airing.push(airing(9, 10, T0 + 40 * WEEK));
    // The source has data for the show: no estimated entries this week.
    assert!(f.week(T0 + 3 * WEEK - DAY, T0 + 2 * WEEK + DAY).is_empty());
    // Unmonitored series: nothing.
    f.watched.clear();
    f.airing.clear();
    f.series[0].monitored = false;
    assert!(f.week(T0 + 3 * WEEK - DAY, T0 + 2 * WEEK + DAY).is_empty());
}

#[test]
fn entries_sorted_and_limited_to_week() {
    let mut f = Fixture::new();
    f.watched.push(watched(1, "Aaa", None));
    f.watched.push(watched(2, "Bbb", None));
    f.airing.push(airing(1, 1, T0 + 2 * DAY));
    f.airing.push(airing(2, 1, T0 + DAY));
    f.airing.push(airing(2, 2, T0 + 20 * DAY));
    let got = f.week(T0, T0);
    assert_eq!(got.iter().map(|e| e.anilist_id).collect::<Vec<_>>(), [2, 1]);
}

#[test]
fn short_alias_never_claims_longer_titles_of_a_followed_show() {
    let mut f = Fixture::new();
    // Matches by substring, as shows added by hand do.
    f.series.push(Series::new("tsuki", "Tsuki no Hanashi"));
    let mut w = watched(1, "Tsuki no Hanashi", Some("tsuki"));
    w.aliases.push("Moon".into());
    f.watched.push(w);
    f.airing.push(airing(1, 3, T0));
    f.entries.push(ep_item("Sailor Moon", 3, T0 + 10));
    assert!(f.week(T0 - DAY, T0 + DAY)[0].feeds.is_empty());
    f.entries.push(ep_item("Moon", 3, T0 + 20));
    f.entries
        .push(item("[Grp] Tsuki no Hanashi TV - 03 [1080p]", T0 + 5));
    assert!(f.week(T0 - DAY, T0 + DAY)[0].feeds[0].title.contains("TV"));
}

#[test]
fn curly_apostrophe_and_colon_do_not_block_a_match() {
    let found = pixeltorrent::schedule::matches_show(
        "Sousou no Frieren",
        &["Frieren: Beyond Journey\u{2019}s End".to_owned()],
        None,
        "[Group] Frieren Beyond Journey's End - 05 [1080p].mkv",
    );
    assert!(found.is_some());
}
