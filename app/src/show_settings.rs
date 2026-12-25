//! Names and seasons of one followed show: clean the list, preview what it
//! matches in the cached feeds, warn about names shared with another show, and
//! save. Previewing reads only.

use crate::commands::CmdError;
use crate::decisions::explain_reason;
use crate::following::{show_key, stem};
use crate::release;
use crate::series::{
    evaluate_candidate, fold_title, title_matches_series, FollowStart, JobAction, SeasonFilter,
    Series,
};
use crate::store::Store;
use std::collections::{BTreeSet, HashSet};

/// Most preview rows returned; the counts cover every release.
pub const PREVIEW_ROWS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    pub title: String,
    pub taken: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct ShowPreview {
    pub rows: Vec<PreviewRow>,
    pub taken: usize,
    pub skipped: usize,
    /// Skipped only because the name carries no season number.
    pub unnumbered: usize,
    pub conflicts: Vec<String>,
    /// Seasons named by the matching releases, lowest first.
    pub seasons_seen: Vec<u32>,
}

impl ShowPreview {
    pub fn summary(&self) -> String {
        let total = self.taken + self.skipped;
        if total == 0 {
            return "No release in your feeds matches these names.".to_owned();
        }
        let mut text = format!("{total} matching in your feeds · {} accepted", self.taken);
        if self.skipped > 0 {
            text.push_str(&format!(" · {} skipped", self.skipped));
        }
        if self.unnumbered > 0 {
            text.push_str(&format!(" ({} without a season number)", self.unnumbered));
        }
        text
    }
}

/// Trimmed names without repeats and without the show's own title.
pub fn clean_names(title: &str, names: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::from([fold_title(title.trim())]);
    names
        .iter()
        .map(|n| n.trim())
        .filter(|n| !n.is_empty() && seen.insert(fold_title(n)))
        .map(str::to_owned)
        .collect()
}

fn load(store: &Store, series_id: &str) -> Result<(Series, Vec<Series>), CmdError> {
    let all = store.load_series()?;
    let series = all
        .iter()
        .find(|s| s.id == series_id)
        .cloned()
        .ok_or_else(|| CmdError::new("not_found", "series not found"))?;
    Ok((series, all))
}

fn feeds_overlap(a: &Series, b: &Series) -> bool {
    a.feed_urls.is_empty()
        || b.feed_urls.is_empty()
        || a.feed_urls.iter().any(|u| b.feed_urls.contains(u))
}

fn conflicts(series: &Series, others: &[Series]) -> Vec<String> {
    let mut out = Vec::new();
    let names = std::iter::once(&series.title).chain(&series.aliases);
    for name in names {
        let folded = fold_title(name.trim());
        for other in others
            .iter()
            .filter(|o| o.id != series.id && feeds_overlap(series, o))
        {
            let used = std::iter::once(&other.title)
                .chain(&other.aliases)
                .any(|n| fold_title(n.trim()) == folded);
            if used {
                out.push(format!(
                    "\"{name}\" is also used by \"{}\". A release matching both downloads for only one of them.",
                    other.title
                ));
            }
        }
    }
    out
}

/// What the show would match with these names and seasons. Episodes already
/// downloaded and the follow start are ignored: this shows matching, not the
/// download queue.
pub fn preview(
    store: &Store,
    series_id: &str,
    names: &[String],
    seasons: &SeasonFilter,
) -> Result<ShowPreview, CmdError> {
    let (mut draft, all) = load(store, series_id)?;
    draft.aliases = clean_names(&draft.title, names);
    draft.seasons = seasons.clone();
    draft.episodes.clear();
    draft.skipped_episodes.clear();
    draft.follow_start = FollowStart::AllCached;
    draft.last_episode = None;
    let mut out = ShowPreview {
        conflicts: conflicts(&draft, &all),
        ..Default::default()
    };
    let feeds = store.load_feeds()?;
    let mut entries = Vec::new();
    for (feed_id, list) in store.load_all_entry_caches()? {
        let allowed = feeds.iter().any(|f| {
            f.id == feed_id && (draft.feed_urls.is_empty() || draft.feed_urls.contains(&f.url))
        });
        if allowed {
            entries.extend(list);
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.time));
    let mut seen_links = HashSet::new();
    let mut seasons_seen = BTreeSet::new();
    for entry in entries {
        if !title_matches_series(&draft, &entry.title) || !seen_links.insert(entry.link.clone()) {
            continue;
        }
        let parsed = release::parse(&entry.title);
        seasons_seen.extend(parsed.season_episodes.iter().filter_map(|e| e.0));
        seasons_seen.extend(parsed.pack_seasons.iter().copied());
        let decision = evaluate_candidate(&draft, &entry.title, 0);
        let taken = matches!(
            decision.action,
            JobAction::Add | JobAction::Hold | JobAction::Upgrade
        );
        if taken {
            out.taken += 1;
        } else {
            out.skipped += 1;
            out.unnumbered += usize::from(decision.reason == "no-season-number");
        }
        if out.rows.len() < PREVIEW_ROWS {
            let reason = if taken {
                "Accepted".to_owned()
            } else {
                explain_reason(&decision.reason, &entry.title, None, Some(&draft.title))
            };
            out.rows.push(PreviewRow {
                title: entry.title,
                taken,
                reason,
            });
        }
    }
    out.seasons_seen = seasons_seen.into_iter().collect();
    Ok(out)
}

/// Save the names and seasons. A removed name also forgets the "this item
/// belongs to that show" picks that would bring it straight back.
pub fn save(
    store: &Store,
    series_id: &str,
    names: &[String],
    seasons: &SeasonFilter,
) -> Result<(), CmdError> {
    let (mut series, _) = load(store, series_id)?;
    let aliases = clean_names(&series.title, names);
    let kept: HashSet<String> = aliases.iter().map(|a| show_key(a)).collect();
    let removed: HashSet<String> = series
        .aliases
        .iter()
        .map(|a| show_key(a))
        .filter(|a| !kept.contains(a))
        .collect();
    if !removed.is_empty() {
        let own = show_key(&series.title);
        let mut picks = store.load_picks()?;
        let before = picks.len();
        picks.retain(|picked, show| !(show_key(show) == own && removed.contains(&stem(picked))));
        if picks.len() != before {
            store.save_picks(&picks)?;
        }
    }
    series.aliases = aliases;
    series.seasons = seasons.clone();
    store.upsert_series(&series)?;
    Ok(())
}
