//! "Following": sort whatever a feed carries into shows, without the user
//! writing a filter. Grouping is pure; follow/unfollow/pick go through the
//! store. No network here.

use crate::commands::CmdError;
use crate::release::{self, ParsedRelease};
use crate::series::{resolution_rank, QualityProfile, Series};
use crate::store::{series_id_for, CachedEntry, Feed, Settings, Store};
use std::collections::{BTreeMap, BTreeSet};

/// User picks for items the parser could not place: stem -> show title.
pub type Picks = BTreeMap<String, String>;

/// Job id stored for episodes that were already in the feed when the show was
/// followed, so only newer episodes download.
pub const ALREADY_OUT: &str = "already-out";

/// Tag-map key for a show, kept apart from torrent info-hashes.
pub fn show_tag_id(show_key: &str) -> String {
    format!("show:{show_key}")
}

pub fn show_key(title: &str) -> String {
    title.trim().to_lowercase()
}

/// Item name without tags and trailing numbers, used to remember a pick.
pub fn stem(title: &str) -> String {
    let parsed = release::parse(title);
    let name = parsed.title.unwrap_or_else(|| title.to_owned());
    let trimmed = name
        .trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace() || "-_.#".contains(c));
    show_key(if trimmed.is_empty() { &name } else { trimmed })
}

/// The show a release belongs to, or `None` when it cannot be placed.
pub fn show_of(title: &str, picks: &Picks) -> Option<(String, ParsedRelease)> {
    let parsed = release::parse(title);
    if !picks.is_empty() {
        if let Some(show) = picks.get(&stem(title)) {
            return Some((show.clone(), parsed));
        }
    }
    if parsed.episodes.is_empty() && parsed.season.is_none() {
        return None;
    }
    let show = parsed.title.clone()?;
    Some((show, parsed))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShowGroup {
    pub key: String,
    pub title: String,
    pub episodes: Vec<(Option<u32>, u32)>,
    pub items: usize,
    /// Set when a series exists for this show and feed.
    pub series_id: Option<String>,
    pub followed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FeedShows {
    pub shows: Vec<ShowGroup>,
    pub unrecognised: Vec<CachedEntry>,
}

pub fn series_for<'a>(series: &'a [Series], feed_url: &str, key: &str) -> Option<&'a Series> {
    series.iter().find(|s| {
        (s.feed_urls.is_empty() || s.feed_urls.iter().any(|u| u == feed_url))
            && (show_key(&s.title) == key || s.aliases.iter().any(|a| show_key(a) == key))
    })
}

/// Sort one feed's items into shows. Followed shows missing from the feed
/// right now are listed too, so they can still be switched off.
pub fn group_shows(
    entries: &[CachedEntry],
    series: &[Series],
    feed_url: &str,
    picks: &Picks,
) -> FeedShows {
    let mut groups: BTreeMap<String, ShowGroup> = BTreeMap::new();
    let mut episodes: BTreeMap<String, BTreeSet<(Option<u32>, u32)>> = BTreeMap::new();
    let mut unrecognised = Vec::new();
    for entry in entries {
        let Some((show, parsed)) = show_of(&entry.title, picks) else {
            unrecognised.push(entry.clone());
            continue;
        };
        let owner = series_for(series, feed_url, &show_key(&show));
        // An alias folds into its series' own card.
        let title = owner.map_or(show, |s| s.title.clone());
        let key = show_key(&title);
        let group = groups.entry(key.clone()).or_insert_with(|| ShowGroup {
            key: key.clone(),
            title,
            series_id: owner.map(|s| s.id.clone()),
            followed: owner.is_some_and(|s| s.monitored),
            ..Default::default()
        });
        group.items += 1;
        let set = episodes.entry(key).or_default();
        set.extend(parsed.season_episodes.iter().copied());
    }
    for s in series.iter().filter(|s| s.monitored) {
        let key = show_key(&s.title);
        if s.feed_urls.iter().any(|u| u == feed_url) && !groups.contains_key(&key) {
            groups.insert(
                key.clone(),
                ShowGroup {
                    key,
                    title: s.title.clone(),
                    series_id: Some(s.id.clone()),
                    followed: true,
                    ..Default::default()
                },
            );
        }
    }
    let shows = groups
        .into_values()
        .map(|mut g| {
            g.episodes = episodes
                .remove(&g.key)
                .unwrap_or_default()
                .into_iter()
                .collect();
            g
        })
        .collect();
    FeedShows {
        shows,
        unrecognised,
    }
}

/// "Episodes 1 to 7", "Episodes 1 to 3, 5", "Season 2, episode 3".
pub fn episode_summary(episodes: &[(Option<u32>, u32)]) -> String {
    let Some(&(season, _)) = episodes.iter().max() else {
        return "No episodes".to_owned();
    };
    let mut numbers: Vec<u32> = episodes
        .iter()
        .filter(|(s, _)| *s == season)
        .map(|&(_, e)| e)
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    let Some(&first) = numbers.first() else {
        return "No episodes".to_owned();
    };
    let mut ranges = Vec::new();
    let mut low = first;
    let mut high = first;
    for &number in &numbers[1..] {
        if high.checked_add(1) == Some(number) {
            high = number;
        } else {
            ranges.push((low, high));
            low = number;
            high = number;
        }
    }
    ranges.push((low, high));
    let list = ranges
        .iter()
        .map(|&(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a} to {b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let text = if numbers.len() == 1 {
        format!("episode {list}")
    } else {
        format!("episodes {list}")
    };
    match season {
        Some(s) => format!("Season {s}, {text}"),
        None => {
            let mut chars = text.chars();
            chars
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        }
    }
}

/// The three plain quality choices offered when adding a feed.
pub fn quality_profile(choice: &str) -> QualityProfile {
    let max_resolution = match choice {
        "1080p" => "1080p",
        "720p" => "720p",
        _ => "",
    };
    QualityProfile {
        max_resolution: max_resolution.to_owned(),
        ..Default::default()
    }
}

pub fn quality_label(choice: &str) -> &'static str {
    match choice {
        "1080p" => "Up to 1080p",
        "720p" => "Up to 720p",
        _ => "Best quality",
    }
}

/// A show title made safe to use as one folder name.
pub fn safe_folder_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = joined.trim_matches(|c: char| c == '.' || c == ' ');
    if name.is_empty() {
        "Show".to_owned()
    } else {
        name.to_owned()
    }
}

fn show_folder(feed_dir: &str, own_folder: bool, settings: &Settings, show: &str) -> String {
    if !own_folder {
        return feed_dir.to_owned();
    }
    let base = if feed_dir.trim().is_empty() {
        settings.save_path.as_str()
    } else {
        feed_dir
    };
    std::path::Path::new(base)
        .join(safe_folder_name(show))
        .to_string_lossy()
        .into_owned()
}

/// Follow one show from one feed. The next poll downloads every cached
/// release of it (the episode followed on and earlier ones); newer episodes
/// then download on their own.
pub fn follow(store: &Store, feed_id: &str, show: &str, _now: u64) -> Result<String, CmdError> {
    let title = show.trim();
    if title.is_empty() {
        return Err(CmdError::new("bad_series", "show name must be non-empty"));
    }
    let feed = store
        .load_feeds()?
        .into_iter()
        .find(|f| f.id == feed_id)
        .ok_or_else(|| CmdError::new("not_found", "feed not found"))?;
    let settings = store.load_settings()?;
    let picks = store.load_picks()?;
    let id = series_id_for(title);
    let mut series = match store.load_series()?.into_iter().find(|s| s.id == id) {
        Some(mut existing) => {
            if !existing.feed_urls.is_empty() && !existing.feed_urls.contains(&feed.url) {
                existing.feed_urls.push(feed.url.clone());
            }
            existing.monitored = true;
            existing
        }
        None => {
            let mut series = Series::new(&id, title);
            series.exact = true;
            series.feed_urls = vec![feed.url.clone()];
            series.profile = quality_profile(&feed.follow_quality);
            series.folder = show_folder(&feed.rule_dir, feed.show_folders, &settings, title);
            series
        }
    };
    let key = show_key(title);
    for (picked, target) in &picks {
        if show_key(target) == key && !series.aliases.iter().any(|a| show_key(a) == *picked) {
            series.aliases.push(picked.clone());
        }
    }
    // Backfill: the next poll downloads the cached releases of this show,
    // the episode followed on and everything before it.
    series.backfill = true;
    store.upsert_series(&series)?;
    Ok(id)
}

/// Stop following; the show's history is kept.
pub fn unfollow(store: &Store, series_id: &str) -> Result<(), CmdError> {
    let mut series = store
        .load_series()?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or_else(|| CmdError::new("not_found", "series not found"))?;
    series.monitored = false;
    store.upsert_series(&series)?;
    Ok(())
}

/// Remember which show an unrecognised item belongs to.
pub fn pick_show(store: &Store, item_title: &str, show: &str) -> Result<(), CmdError> {
    let show = show.trim();
    let stem = stem(item_title);
    if show.is_empty() || stem.is_empty() {
        return Err(CmdError::new("bad_series", "show name must be non-empty"));
    }
    let mut picks = store.load_picks()?;
    picks.insert(stem.clone(), show.to_owned());
    store.save_picks(&picks)?;
    let key = show_key(show);
    for mut series in store.load_series()? {
        if show_key(&series.title) == key && !series.aliases.iter().any(|a| show_key(a) == stem) {
            series.aliases.push(stem.clone());
            store.upsert_series(&series)?;
        }
    }
    Ok(())
}

/// Higher is better: source quality first, then resolution.
pub fn release_rank(title: &str) -> u32 {
    let p = release::parse(title);
    let quality = u32::from(p.quality.map(|q| q.rank()).unwrap_or(0));
    let resolution = u32::from(resolution_rank(p.resolution.as_deref().unwrap_or("")));
    resolution * 100 + quality
}

#[derive(Debug, Clone)]
pub struct SearchGroup {
    /// "Show - episode 7", or the raw title for items that are not episodes.
    pub heading: String,
    pub show_key: String,
    /// Best first; the first one is the recommendation.
    pub releases: Vec<CachedEntry>,
}

/// Plain-language reason for recommending a release.
pub fn pick_reason(title: &str, choices: usize) -> String {
    let p = release::parse(title);
    let mut words = Vec::new();
    if let Some(r) = p.resolution {
        words.push(r);
    }
    if let Some(s) = p.source {
        words.push(s);
    }
    if let Some(g) = p.group {
        words.push(format!("from {g}"));
    }
    let what = if words.is_empty() {
        "no quality details in the name".to_owned()
    } else {
        words.join(" ")
    };
    if choices > 1 {
        format!("Highest quality of {choices}: {what}")
    } else {
        what
    }
}

/// Group search hits by show and episode, newest group first.
pub fn search_groups(hits: &[CachedEntry], picks: &Picks) -> Vec<SearchGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, SearchGroup> = BTreeMap::new();
    for hit in hits {
        let (id, heading, show) = match show_of(&hit.title, picks) {
            Some((show, parsed)) => {
                let label = release::episode_label(&parsed).unwrap_or_default();
                let heading = if label.is_empty() {
                    show.clone()
                } else {
                    format!("{show}  {label}")
                };
                let key = show_key(&show);
                (format!("{key}\n{label}"), heading, key)
            }
            None => (hit.title.clone(), hit.title.clone(), show_key(&hit.title)),
        };
        let group = groups.entry(id.clone()).or_insert_with(|| {
            order.push(id);
            SearchGroup {
                heading,
                show_key: show,
                releases: Vec::new(),
            }
        });
        if !group.releases.iter().any(|r| r.link == hit.link) {
            group.releases.push(hit.clone());
        }
    }
    order
        .into_iter()
        .filter_map(|id| groups.remove(&id))
        .map(|mut g| {
            g.releases
                .sort_by_key(|r| std::cmp::Reverse(release_rank(&r.title)));
            g
        })
        .collect()
}

/// What the app will do with one feed item, in words the item panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStatus {
    /// The show the item belongs to, when it could be placed.
    pub show: Option<String>,
    /// The followed series covering the item, when there is one.
    pub series_id: Option<String>,
    pub followed: bool,
    pub will_download: bool,
    pub text: String,
}

/// Explain an item: followed shows are judged by the series rules, anything
/// else by `rule_hit` (the name of the download rule or feed filter that
/// matched it, if any).
pub fn item_status(
    series: &[Series],
    feed_url: &str,
    picks: &Picks,
    title: &str,
    rule_hit: Option<&str>,
    now: u64,
) -> ItemStatus {
    item_status_with_record(series, feed_url, picks, title, rule_hit, now, None)
}

/// Like [`item_status`], preferring the stored poll outcome explanation for
/// followed shows so the deciding reason stays as it was when decided.
pub fn item_status_with_record(
    series: &[Series],
    feed_url: &str,
    picks: &Picks,
    title: &str,
    rule_hit: Option<&str>,
    now: u64,
    record: Option<&crate::decisions::DecisionRecord>,
) -> ItemStatus {
    let show = show_of(title, picks).map(|(s, _)| s);
    let owner = show
        .as_deref()
        .and_then(|s| series_for(series, feed_url, &show_key(s)))
        .filter(|s| s.monitored);
    if let (Some(owner), Some(name)) = (owner, show.as_deref()) {
        let decision = crate::series::evaluate_candidate(owner, title, now);
        let will = matches!(
            decision.action,
            crate::series::JobAction::Add | crate::series::JobAction::Upgrade
        );
        let held = crate::show_download::holds(owner)
            .into_iter()
            .find(|(_, held, until)| held == title && *until > now);
        let text = if let Some((_, _, until)) = held {
            format!(
                "Waiting for a preferred release. This one downloads on {} unless a better one appears.",
                crate::show_download::when(until)
            )
        } else if will && crate::catch_up::holds_back(owner, &decision.episodes, now) {
            "Waiting: catching up on older episodes, this one starts on a later day.".to_owned()
        } else if will {
            format!("Will download automatically. You follow {}.", owner.title)
        } else {
            let winner = decision
                .keys
                .iter()
                .find_map(|k| owner.episodes.get(k))
                .map(|st| st.title.as_str())
                .filter(|t| *t != title);
            match record.filter(|r| {
                r.title == title
                    && r.series_id.is_some()
                    && matches!(r.outcome.as_str(), "skipped" | "waiting" | "failed")
            }) {
                Some(rec) => rec.explanation.clone(),
                None => format!(
                    "You follow {name}. {}",
                    crate::decisions::explain_reason(
                        &decision.reason,
                        title,
                        winner,
                        Some(&owner.title)
                    )
                ),
            }
        };
        return ItemStatus {
            show,
            series_id: Some(owner.id.clone()),
            followed: true,
            will_download: will,
            text,
        };
    }
    let (will_download, text) = match (rule_hit, show.as_deref()) {
        (Some(rule), _) => (
            true,
            format!("Will download automatically. Matches {rule}."),
        ),
        (None, Some(name)) => (
            false,
            format!("Not followed, so it will not download. Follow {name} to get new episodes."),
        ),
        (None, None) => (
            false,
            "Not followed and no rule matches, so it will not download.".to_owned(),
        ),
    };
    ItemStatus {
        show,
        series_id: None,
        followed: false,
        will_download,
        text,
    }
}

/// Turn a followed show on or off without touching what it has downloaded.
pub fn set_monitored(store: &Store, series_id: &str, monitored: bool) -> Result<(), CmdError> {
    let mut series = store
        .load_series()?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or_else(|| CmdError::new("not_found", "series not found"))?;
    series.monitored = monitored;
    store.upsert_series(&series)?;
    Ok(())
}

/// Follow a show from one of its releases: a new show starts with that
/// release's format (version such as OV, codecs, source, resolution) so it
/// keeps fetching what the user followed. The video codec is only a
/// preference (other codecs still download when it is not available); the
/// other settings are strict. Settings stay editable in the RSS
/// Downloader. A show that is already followed keeps its settings.
pub fn follow_release(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    now: u64,
) -> Result<String, CmdError> {
    let existed = store
        .load_series()?
        .iter()
        .any(|s| s.id == series_id_for(show.trim()));
    let id = follow(store, feed_id, show, now)?;
    if !existed && !release.trim().is_empty() {
        let parsed = release::parse(release);
        if let Some(mut series) = store.load_series()?.into_iter().find(|s| s.id == id) {
            let p = &mut series.profile;
            for (slot, value) in [
                (&mut p.version, parsed.version),
                (&mut p.preferred_codec, parsed.video_codec),
                (&mut p.preferred_channels, parsed.audio_channels),
                (&mut p.audio_codec, parsed.audio_codec),
                (&mut p.source, parsed.source),
                (&mut p.max_resolution, parsed.resolution),
            ] {
                if let Some(v) = value {
                    if slot.trim().is_empty() {
                        *slot = v;
                    }
                }
            }
            store.upsert_series(&series)?;
        }
    }
    Ok(id)
}

/// Options chosen in the Follow dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowOptions {
    pub start: crate::series::FollowStart,
    pub from: Option<(Option<u32>, u32)>,
    /// Preferred video codec chosen in the dialog (`HEVC`, `H.264`, `AV1`).
    /// An empty string is "No preference". `None` asks for nothing: the show
    /// keeps what it has, or takes it from the release it was followed from.
    /// It is a soft preference, never a filter.
    pub codec: Option<String>,
    /// Seasons chosen in the dialog. `None` keeps what the show has.
    pub seasons: Option<crate::series::SeasonFilter>,
    /// Older episodes a day. `None` keeps what the show has, 0 removes it.
    pub per_day: Option<u32>,
}

/// The codec the Follow dialog opens with: the followed show's own, else the
/// one of the release it is followed from. Empty is "No preference".
pub fn dialog_codec(store: &Store, show: &str, release: &str, series_id: Option<&str>) -> String {
    let id = series_id
        .map(str::to_owned)
        .unwrap_or_else(|| series_id_for(show.trim()));
    let saved = store
        .load_series()
        .ok()
        .and_then(|all| all.into_iter().find(|s| s.id == id));
    match saved {
        Some(series) => series.profile.preferred_codec,
        None => release::parse(release).video_codec.unwrap_or_default(),
    }
}

/// Video codecs offered in the Follow dialog, as the release parser names them.
pub const FOLLOW_CODECS: [&str; 3] = ["HEVC", "H.264", "AV1"];

impl Default for FollowOptions {
    fn default() -> Self {
        Self {
            start: crate::series::FollowStart::AllCached,
            from: None,
            codec: None,
            seasons: None,
            per_day: None,
        }
    }
}

/// Parse the Follow dialog's starting-episode box: `3`, `03`, `S01E03` or
/// `1x03`. Returns `(season, episode)` with `None` season for absolute numbers.
pub fn parse_episode_start(text: &str) -> Option<(Option<u32>, u32)> {
    let t = text.trim().to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    let parsed = if let Some(rest) = t.strip_prefix('s') {
        let (s, e) = rest.split_once('e')?;
        (Some(s.parse::<u32>().ok()?), e.parse::<u32>().ok()?)
    } else if let Some((s, e)) = t.split_once('x') {
        (Some(s.parse::<u32>().ok()?), e.parse::<u32>().ok()?)
    } else {
        (None, t.parse::<u32>().ok()?)
    };
    (parsed.1 > 0).then_some(parsed)
}

/// One cached release evaluated for Follow preview or confirmation.
#[derive(Debug, Clone)]
pub struct FollowPreviewRow {
    pub feed_id: String,
    pub title: String,
    pub link: String,
    pub key: String,
    pub time: u64,
    pub action: crate::series::JobAction,
    pub reason: String,
    pub episodes: Vec<(Option<u32>, u32)>,
    pub summary: String,
    pub will_download: bool,
    pub waiting: bool,
}

/// What Follow would do with the cached releases, shared by preview and the
/// actual confirmed download.
#[derive(Debug, Clone, Default)]
pub struct FollowPreview {
    pub rows: Vec<FollowPreviewRow>,
    pub download_count: usize,
    pub episode_count: usize,
    pub waiting_count: usize,
    /// Skipped releases that fall before the chosen start point.
    pub skipped_before_start: usize,
    /// Skipped releases whose numbering does not match the start point.
    pub skipped_mixed: usize,
    /// Skipped alternate releases (duplicates, covered episodes, worse formats).
    pub skipped_alternates: usize,
    /// Skipped releases from seasons that are not followed.
    pub skipped_seasons: usize,
    pub highest_known: Option<(Option<u32>, u32)>,
    /// The start cutoff after resolving a bare episode number against the
    /// show's numbering, as persisted when the follow is confirmed.
    pub resolved_from: Option<(u32, u32)>,
    /// Confirming stops the show's downloads from its other feeds.
    pub drops_feeds: bool,
}

impl FollowPreview {
    pub fn summary(&self) -> String {
        let releases = if self.download_count == 1 {
            "1 release".to_owned()
        } else {
            format!("{} releases", self.download_count)
        };
        let eps = if self.episode_count == 1 {
            "1 episode".to_owned()
        } else {
            format!("{} episodes", self.episode_count)
        };
        let mut text = format!("{releases} · {eps}");
        if self.waiting_count > 0 {
            text.push_str(&format!(" · {} waiting", self.waiting_count));
        }
        if self.skipped_before_start > 0 {
            text.push_str(&format!(
                " · {} before start skipped",
                self.skipped_before_start
            ));
        }
        if self.skipped_mixed > 0 {
            text.push_str(&format!(
                " · {} mixed numbering skipped",
                self.skipped_mixed
            ));
        }
        if self.skipped_seasons > 0 {
            text.push_str(&format!(
                " · {} outside your seasons skipped",
                self.skipped_seasons
            ));
        }
        if self.skipped_alternates > 0 {
            let word = if self.skipped_alternates == 1 {
                "alternate"
            } else {
                "alternates"
            };
            text.push_str(&format!(" · {} {word} skipped", self.skipped_alternates));
        }
        if self.drops_feeds {
            text.push_str(" · this feed only, its other feeds are dropped");
        }
        text
    }
}

/// What a Follow started from the calendar adds to the usual dialog. The
/// default changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowExtra {
    /// Update this series instead of the one named by the show title.
    pub series_id: Option<String>,
    /// Other names of the show, stored on the series.
    pub aliases: Vec<String>,
    /// Download from the chosen feed only (dropping the others).
    pub only_this_feed: bool,
}

/// Build (without saving) the series a Follow dialog would create or update,
/// including release-format inheritance for a brand new show. An empty
/// `feed_id` follows on every feed (only the calendar does that).
fn build_follow_series(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    codec: Option<&str>,
    extra: &FollowExtra,
) -> Result<Series, CmdError> {
    let title = show.trim();
    if title.is_empty() {
        return Err(CmdError::new("bad_series", "show name must be non-empty"));
    }
    let feed = if feed_id.is_empty() {
        None
    } else {
        Some(
            store
                .load_feeds()?
                .into_iter()
                .find(|f| f.id == feed_id)
                .ok_or_else(|| CmdError::new("not_found", "feed not found"))?,
        )
    };
    let settings = store.load_settings()?;
    let picks = store.load_picks()?;
    let id = extra
        .series_id
        .clone()
        .unwrap_or_else(|| series_id_for(title));
    let found = store.load_series()?.into_iter().find(|s| s.id == id);
    let existed = found.is_some();
    let mut series = match found {
        Some(mut existing) => {
            match &feed {
                Some(f) if extra.only_this_feed => existing.feed_urls = vec![f.url.clone()],
                Some(f) => {
                    if !existing.feed_urls.is_empty() && !existing.feed_urls.contains(&f.url) {
                        existing.feed_urls.push(f.url.clone());
                    }
                }
                None => existing.feed_urls.clear(),
            }
            existing.monitored = true;
            existing
        }
        None => {
            let mut series = Series::new(&id, title);
            series.exact = true;
            if let Some(f) = &feed {
                series.feed_urls = vec![f.url.clone()];
                series.profile = quality_profile(&f.follow_quality);
                series.folder = show_folder(&f.rule_dir, f.show_folders, &settings, title);
            }
            series
        }
    };
    let key = show_key(title);
    for (picked, target) in &picks {
        if show_key(target) == key && !series.aliases.iter().any(|a| show_key(a) == *picked) {
            series.aliases.push(picked.clone());
        }
    }
    // A show that matches by substring would claim every title containing a
    // short AniList synonym, so only whole-name shows take the extra names.
    for alias in extra.aliases.iter().filter(|_| series.exact) {
        let k = show_key(alias);
        if !k.is_empty()
            && k != show_key(&series.title)
            && !series.aliases.iter().any(|a| show_key(a) == k)
        {
            series.aliases.push(alias.trim().to_owned());
        }
    }
    if !existed && !release.trim().is_empty() {
        let parsed = release::parse(release);
        let p = &mut series.profile;
        for (slot, value) in [
            (&mut p.version, parsed.version),
            (&mut p.preferred_codec, parsed.video_codec),
            (&mut p.preferred_channels, parsed.audio_channels),
            (&mut p.audio_codec, parsed.audio_codec),
            (&mut p.source, parsed.source),
            (&mut p.max_resolution, parsed.resolution),
        ] {
            if let Some(v) = value {
                if slot.trim().is_empty() {
                    *slot = v;
                }
            }
        }
    }
    // A codec picked in the dialog replaces the one inherited from the
    // release. Both preview and confirm build the series here, so they agree.
    if let Some(c) = codec.map(str::trim) {
        series.profile.preferred_codec = c.to_owned();
    }
    Ok(series)
}

fn apply_seasons(series: &mut Series, opts: &FollowOptions) {
    if let Some(seasons) = &opts.seasons {
        series.seasons = seasons.clone();
    }
}

fn preview_from_series(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    opts: &FollowOptions,
    now: u64,
) -> FollowPreview {
    use crate::series::{episode_key, evaluate_candidate, record_episode, JobAction};
    let mut draft = series.clone();
    draft.monitored = true;
    draft.backfill = false;
    draft.follow_start = opts.start;
    draft.follow_after = None;
    draft.follow_queue.clear();

    let allowed_feed =
        |url: &str| draft.feed_urls.is_empty() || draft.feed_urls.iter().any(|u| u == url);
    let mut candidates: Vec<(String, CachedEntry)> = Vec::new();
    for (feed_id, entries) in caches {
        let Some(feed) = feeds.iter().find(|f| &f.id == feed_id) else {
            continue;
        };
        if !allowed_feed(&feed.url) {
            continue;
        }
        for entry in entries {
            if crate::series::title_matches_series(&draft, &entry.title) {
                candidates.push((feed_id.clone(), entry.clone()));
            }
        }
    }
    // Highest known episode: cached releases, followed history, and last_episode.
    let mut highest: Option<(Option<u32>, u32)> = draft.last_episode;
    let mut max_season: Option<u32> = None;
    let mut bump = |ep: (Option<u32>, u32)| {
        if let Some(s) = ep.0 {
            max_season = Some(max_season.map_or(s, |m| m.max(s)));
        }
        if ep.1 == crate::rss::SEASON_ONLY {
            return;
        }
        let rank = (ep.0.unwrap_or(0), ep.1);
        if highest.is_none_or(|h| rank > (h.0.unwrap_or(0), h.1)) {
            highest = Some(ep);
        }
    };
    for (_, entry) in &candidates {
        for ep in release::parse(&entry.title).season_episodes {
            bump(ep);
        }
    }
    for k in draft.episodes.keys() {
        if let Some(rest) = k.strip_prefix('S') {
            if let Some((s, e)) = rest.split_once('E') {
                if let (Ok(s), Ok(e)) = (s.parse::<u32>(), e.parse::<u32>()) {
                    bump((Some(s), e));
                }
            }
        } else if let Some(rest) = k.strip_prefix('E') {
            if let Ok(e) = rest.parse::<u32>() {
                bump((None, e));
            }
        }
    }
    if opts.start == crate::series::FollowStart::FutureOnly {
        draft.follow_after = highest.map(|(s, e)| (s.unwrap_or(0), e));
    }
    // A bare episode number ("3") means episode 3 of the show's numbering:
    // the latest season for a seasonal show, absolute for an absolute show.
    let resolved_from = opts.from.map(|(season, ep)| match season {
        Some(s) => (s, ep),
        None => match highest.and_then(|(s, _)| s).or(max_season) {
            Some(s) => (s, ep),
            None => (0, ep),
        },
    });
    draft.follow_from = resolved_from;

    // Equal quality: the preferred codec goes first so it wins the episode
    // and the other codec is the duplicate. Without a preference this key is
    // always false and the order is unchanged.
    let preferred_codec = draft.profile.preferred_codec.trim().to_owned();
    let codec_match = |title: &str| {
        !preferred_codec.is_empty()
            && release::parse(title)
                .video_codec
                .is_some_and(|c| c.eq_ignore_ascii_case(&preferred_codec))
    };
    candidates.sort_by(|a, b| {
        release_rank(&b.1.title)
            .cmp(&release_rank(&a.1.title))
            .then_with(|| codec_match(&b.1.title).cmp(&codec_match(&a.1.title)))
            .then_with(|| b.1.time.cmp(&a.1.time))
            .then_with(|| a.1.title.cmp(&b.1.title))
    });
    let mut preview = FollowPreview {
        highest_known: highest,
        resolved_from,
        ..Default::default()
    };
    let mut seen_links = std::collections::HashSet::new();
    let mut working = draft;
    for (feed_id, entry) in candidates {
        if !seen_links.insert(entry.link.clone()) {
            continue;
        }
        let decision = evaluate_candidate(&working, &entry.title, now);
        let summary = release::episode_label(&decision.parsed)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| entry.title.clone());
        let will_download = matches!(decision.action, JobAction::Add | JobAction::Upgrade);
        let waiting = decision.action == JobAction::Hold;
        match decision.action {
            JobAction::Add | JobAction::Upgrade | JobAction::Hold => {
                if waiting {
                    preview.waiting_count += 1;
                } else {
                    preview.download_count += 1;
                }
                preview.episode_count += decision
                    .keys
                    .iter()
                    .filter(|k| !k.ends_with("PACK"))
                    .count()
                    .max(1);
                record_episode(
                    &mut working,
                    &decision,
                    if waiting { "" } else { "preview" },
                    &entry.title,
                    &entry.link,
                    now,
                );
                let _ = episode_key;
            }
            JobAction::Ignore => match decision.reason.as_str() {
                "outside-follow-start" => preview.skipped_before_start += 1,
                "mixed-numbering" => preview.skipped_mixed += 1,
                "season-not-followed" | "no-season-number" => preview.skipped_seasons += 1,
                _ => preview.skipped_alternates += 1,
            },
        }
        // A duplicate that lost to the preferred codec says so.
        let mut reason = decision.reason;
        if reason == "duplicate"
            && !preferred_codec.is_empty()
            && !codec_match(&entry.title)
            && decision.keys.iter().any(|k| {
                working
                    .episodes
                    .get(k)
                    .is_some_and(|st| st.video_codec.eq_ignore_ascii_case(&preferred_codec))
            })
        {
            reason = "codec-preference-lost".to_owned();
        }
        preview.rows.push(FollowPreviewRow {
            feed_id,
            title: entry.title,
            link: entry.link,
            key: entry.key,
            time: entry.time,
            action: decision.action,
            reason,
            episodes: decision.episodes,
            summary,
            will_download,
            waiting,
        });
    }
    preview
}

/// Preview what Follow would queue for the cached releases of this show.
/// Reads only; nothing is saved or downloaded.
pub fn preview_follow(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &FollowOptions,
    now: u64,
) -> Result<FollowPreview, CmdError> {
    preview_follow_with(
        store,
        feed_id,
        show,
        release,
        opts,
        now,
        &FollowExtra::default(),
    )
}

/// [`preview_follow`] with the calendar's additions.
pub fn preview_follow_with(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &FollowOptions,
    now: u64,
    extra: &FollowExtra,
) -> Result<FollowPreview, CmdError> {
    if opts.start == crate::series::FollowStart::FromEpisode && opts.from.is_none() {
        return Err(CmdError::new(
            "bad_series",
            "choose a starting episode for this follow option",
        ));
    }
    let mut series =
        build_follow_series(store, feed_id, show, release, opts.codec.as_deref(), extra)?;
    apply_seasons(&mut series, opts);
    let feeds = store.load_feeds()?;
    let caches = store.load_all_entry_caches()?;
    let mut preview = preview_from_series(&series, &feeds, &caches, opts, now);
    preview.drops_feeds = extra.only_this_feed
        && store
            .load_series()?
            .iter()
            .find(|s| s.id == series.id)
            .is_some_and(|old| {
                old.feed_urls.iter().any(|u| !series.feed_urls.contains(u))
                    || (old.feed_urls.is_empty() && feeds.len() > 1)
            });
    Ok(preview)
}

/// Confirm Follow with the chosen options. The approved cached releases from
/// the same selection used by the preview are queued for intake; the series
/// policy persists so later polls never add earlier episodes.
pub fn confirm_follow(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &FollowOptions,
    now: u64,
) -> Result<(String, FollowPreview), CmdError> {
    confirm_follow_with(
        store,
        feed_id,
        show,
        release,
        opts,
        now,
        &FollowExtra::default(),
    )
}

/// [`confirm_follow`] with the calendar's additions.
pub fn confirm_follow_with(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &FollowOptions,
    now: u64,
    extra: &FollowExtra,
) -> Result<(String, FollowPreview), CmdError> {
    if opts.start == crate::series::FollowStart::FromEpisode && opts.from.is_none() {
        return Err(CmdError::new(
            "bad_series",
            "choose a starting episode for this follow option",
        ));
    }
    let mut series =
        build_follow_series(store, feed_id, show, release, opts.codec.as_deref(), extra)?;
    apply_seasons(&mut series, opts);
    let feeds = store.load_feeds()?;
    let caches = store.load_all_entry_caches()?;
    let preview = preview_from_series(&series, &feeds, &caches, opts, now);
    series.follow_start = opts.start;
    series.follow_from = preview.resolved_from;
    series.follow_after = if opts.start == crate::series::FollowStart::FutureOnly {
        preview.highest_known.map(|(s, e)| (s.unwrap_or(0), e))
    } else {
        None
    };
    series.backfill = false;
    // Releases still queued that the feed cache has since dropped stay queued:
    // with a daily limit they can wait for weeks.
    let cached: std::collections::HashSet<&str> = caches
        .iter()
        .flat_map(|(_, list)| list)
        .map(|e| e.link.as_str())
        .collect();
    let mut kept = std::mem::take(&mut series.follow_queue);
    kept.retain(|p| {
        !cached.contains(p.link.as_str())
            && crate::series::evaluate_candidate(&series, &p.title, now).action
                != crate::series::JobAction::Ignore
    });
    series.follow_queue = preview
        .rows
        .iter()
        .filter(|r| r.will_download || r.waiting)
        .map(|r| crate::series::PendingRelease {
            feed_id: r.feed_id.clone(),
            title: r.title.clone(),
            link: r.link.clone(),
            key: r.key.clone(),
            time: r.time,
        })
        .collect();
    series.follow_queue.extend(kept);
    match opts.per_day {
        Some(0) => series.catch_up = None,
        // Everything out now is older, so it starts a few a day, oldest first.
        Some(per_day) => {
            let titles = series.follow_queue.iter().map(|p| p.title.as_str());
            let mut catch_up = crate::catch_up::starting(&series, per_day, titles);
            catch_up.taken = series.catch_up.take().map_or_else(Vec::new, |c| c.taken);
            series.catch_up = Some(catch_up);
        }
        None => {}
    }
    let id = series.id.clone();
    store.upsert_series(&series)?;
    Ok((id, preview))
}

/// Shorten followed-show names that were saved as a whole release title
/// ("Show S01E11 1080p WEB-DL ...") back to the show name, so later episodes
/// match. Returns how many were changed.
pub fn clean_series_titles(store: &Store) -> Result<usize, CmdError> {
    let mut changed = 0;
    for mut s in store.load_series()? {
        let Some(clean) = release::parse(&s.title).title else {
            continue;
        };
        let shorter = clean.len() < s.title.len()
            && s.title.to_lowercase().starts_with(&clean.to_lowercase());
        if shorter {
            s.title = clean;
            store.upsert_series(&s)?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// Settings of a followed show that the RSS Downloader editor can change.
/// Empty strings mean "any"; they only affect future downloads, so episodes
/// already downloaded are never fetched again in the new format.
#[derive(Debug, Clone, Default)]
pub struct SeriesEdit {
    pub max_resolution: String,
    pub min_quality: String,
    pub source: String,
    pub video_codec: String,
    /// True: only this codec downloads. False: it is a preference and
    /// other codecs still download when it is not available.
    pub codec_strict: bool,
    /// The other codec slot, kept as-is: with `codec_strict` it is the
    /// preferred codec, otherwise the strict one. Callers that edit only
    /// one slot pass the stored value here so an untouched slot survives.
    pub preferred_codec: String,
    pub audio_codec: String,
    /// Audio channels ("2.0", "5.1", "6.1", "7.1"); only matching releases download.
    pub audio_channels: String,
    pub version: String,
    pub group: String,
    pub folder: String,
    /// Feed URLs the show is followed on; empty means every feed.
    pub feed_urls: Vec<String>,
}

/// Merge an editor draft onto the latest stored profile: fields the draft
/// changed relative to the profile the editor loaded (`baseline`) win;
/// untouched fields keep the stored values, so a preset/manager edit made
/// while the editor was open is never overwritten by saving the editor.
/// Codec slots are handled slot-wise: turning strict on or off replaces the
/// shown slot and clears the other, so turning strict off always clears
/// the strict filter. In a `SeriesEdit`, `video_codec` holds the shown
/// codec in both modes and `preferred_codec` is ignored here.
pub fn edited_profile(
    stored: &crate::series::QualityProfile,
    baseline: &crate::series::QualityProfile,
    edit: &SeriesEdit,
) -> crate::series::QualityProfile {
    let mut p = stored.clone();
    if edit.max_resolution != baseline.max_resolution {
        p.max_resolution = edit.max_resolution.clone();
    }
    if edit.min_quality != baseline.min_quality {
        p.min_quality = edit.min_quality.clone();
    }
    if edit.source != baseline.source {
        p.source = edit.source.clone();
    }
    if edit.audio_codec != baseline.audio_codec {
        p.audio_codec = edit.audio_codec.clone();
    }
    if edit.audio_channels != baseline.preferred_channels {
        p.preferred_channels = edit.audio_channels.clone();
    }
    if edit.version != baseline.version {
        p.version = edit.version.clone();
    }
    if edit.group != baseline.required_group {
        p.required_group = edit.group.clone();
    }
    let base_strict = !baseline.video_codec.trim().is_empty();
    // Choosing Any (empty shown codec) as a change clears both slots,
    // also when strict was switched on first; an untouched Any (baseline
    // shown slot empty and strictness unchanged) keeps the stored pair.
    let baseline_shown = if base_strict {
        baseline.video_codec.trim()
    } else {
        baseline.preferred_codec.trim()
    };
    let any_chosen = edit.video_codec.trim().is_empty()
        && (!baseline_shown.is_empty() || edit.codec_strict != base_strict);
    if any_chosen {
        p.video_codec.clear();
        p.preferred_codec.clear();
    } else if edit.codec_strict {
        if edit.video_codec != baseline.video_codec {
            p.video_codec = edit.video_codec.clone();
            // Clearing the other slot belongs to switching strict on, never
            // to merely changing the strict value.
            if !base_strict {
                p.preferred_codec.clear();
            }
        }
    } else if edit.video_codec != baseline.preferred_codec || base_strict {
        p.preferred_codec = edit.video_codec.clone();
        if base_strict {
            p.video_codec.clear();
        }
    }
    p
}

/// Whether saving `edit` would change anything on `stored` (the "unsaved
/// edits" question): the merged profile differs from the stored one.
pub fn draft_differs(
    stored: &crate::series::QualityProfile,
    baseline: &crate::series::QualityProfile,
    edit: &SeriesEdit,
) -> bool {
    edited_profile(stored, baseline, edit) != *stored
}

pub fn edit_series(store: &Store, series_id: &str, edit: &SeriesEdit) -> Result<(), CmdError> {
    // Held across load+save so a preset assignment cannot interleave.
    let _guard = store
        .quality_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut series = store
        .load_series_locked()?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or_else(|| CmdError::new("not_found", "series not found"))?;
    let before = series.profile.clone();
    let profile = &mut series.profile;
    profile.max_resolution = edit.max_resolution.trim().to_owned();
    profile.min_quality = edit.min_quality.trim().to_owned();
    profile.source = edit.source.trim().to_owned();
    let codec = edit.video_codec.trim().to_owned();
    let other = edit.preferred_codec.trim().to_owned();
    if edit.codec_strict {
        profile.video_codec = codec;
        profile.preferred_codec = other;
    } else {
        profile.video_codec = other;
        profile.preferred_codec = codec;
    }
    profile.audio_codec = edit.audio_codec.trim().to_owned();
    profile.preferred_channels = edit.audio_channels.trim().to_owned();
    profile.version = edit.version.trim().to_owned();
    profile.required_group = edit.group.trim().to_owned();
    series.folder = edit.folder.trim().to_owned();
    series.feed_urls = edit.feed_urls.clone();
    // A direct quality edit unlinks the preset; folder/feed edits keep it.
    if series.profile != before {
        series.preset_id = None;
    }
    store.upsert_series(&series)?;
    Ok(())
}
