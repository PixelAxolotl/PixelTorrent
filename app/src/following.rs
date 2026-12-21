//! "Following": sort whatever a feed carries into shows, without the user
//! writing a filter. Grouping is pure; follow/unfollow/pick go through the
//! store. No network here.

use crate::commands::CmdError;
use crate::release::{self, ParsedRelease};
use crate::series::{resolution_rank, QualityProfile, Series};
use crate::store::{series_id_for, CachedEntry, Settings, Store};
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

/// "Episodes 1 to 7", "Season 2, episode 3".
pub fn episode_summary(episodes: &[(Option<u32>, u32)]) -> String {
    let Some(&(season, _)) = episodes.iter().max() else {
        return "No episodes".to_owned();
    };
    let numbers: Vec<u32> = episodes
        .iter()
        .filter(|(s, _)| *s == season)
        .map(|&(_, e)| e)
        .collect();
    let (Some(&low), Some(&high)) = (numbers.iter().min(), numbers.iter().max()) else {
        return "No episodes".to_owned();
    };
    let text = if low == high {
        format!("episode {low}")
    } else {
        format!("episodes {low} to {high}")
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
    let show = show_of(title, picks).map(|(s, _)| s);
    let owner = show
        .as_deref()
        .and_then(|s| series_for(series, feed_url, &show_key(s)))
        .filter(|s| s.monitored);
    if let (Some(owner), Some(name)) = (owner, show.as_deref()) {
        let will = matches!(
            crate::series::evaluate_candidate(owner, title, now).action,
            crate::series::JobAction::Add | crate::series::JobAction::Upgrade
        );
        let text = if will {
            format!("Will download automatically. You follow {}.", owner.title)
        } else {
            format!(
                "You follow {name}, but this one will not download: you already have it, it is older than where you started, or it is outside your quality limit."
            )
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
    pub audio_codec: String,
    /// Audio channels ("2.0", "5.1", "6.1", "7.1"); only matching releases download.
    pub audio_channels: String,
    pub version: String,
    pub group: String,
    pub folder: String,
    /// Feed URLs the show is followed on; empty means every feed.
    pub feed_urls: Vec<String>,
}

pub fn edit_series(store: &Store, series_id: &str, edit: &SeriesEdit) -> Result<(), CmdError> {
    let mut series = store
        .load_series()?
        .into_iter()
        .find(|s| s.id == series_id)
        .ok_or_else(|| CmdError::new("not_found", "series not found"))?;
    let profile = &mut series.profile;
    profile.max_resolution = edit.max_resolution.trim().to_owned();
    profile.min_quality = edit.min_quality.trim().to_owned();
    profile.source = edit.source.trim().to_owned();
    let codec = edit.video_codec.trim().to_owned();
    if edit.codec_strict {
        profile.video_codec = codec;
        profile.preferred_codec.clear();
    } else {
        profile.video_codec.clear();
        profile.preferred_codec = codec;
    }
    profile.audio_codec = edit.audio_codec.trim().to_owned();
    profile.preferred_channels = edit.audio_channels.trim().to_owned();
    profile.version = edit.version.trim().to_owned();
    profile.required_group = edit.group.trim().to_owned();
    series.folder = edit.folder.trim().to_owned();
    series.feed_urls = edit.feed_urls.clone();
    store.upsert_series(&series)?;
    Ok(())
}
