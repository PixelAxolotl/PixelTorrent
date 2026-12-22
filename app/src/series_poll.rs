//! Series matching for the RSS poll worker: pure planning helpers.
//!
//! No network, no locks. The worker (`main.rs`) owns fetching bytes and all
//! engine/store mutation; this module only decides which feed items belong to
//! which monitored series and which expired holds need downloading.

use crate::rss::NewLink;
use crate::series::{
    evaluate_candidate, record_episode, title_matches_series, CandidateMatch, Series,
};
use crate::store::{CachedEntry, Feed};
use std::collections::HashSet;

/// One feed item owned by a monitored series, with the match already made.
#[derive(Debug, Clone)]
pub struct SeriesPlan {
    pub series_index: usize,
    pub series_id: String,
    pub series_title: String,
    /// Series folder override (empty means fall back to feed rule dir).
    pub folder: String,
    pub decision: CandidateMatch,
    pub item_key: String,
    pub item_title: String,
    pub item_link: String,
    pub feed_id: String,
    pub feed_url: String,
}

/// An expired hold whose stored held link should download now.
#[derive(Debug, Clone)]
pub struct HoldPlan {
    pub series_index: usize,
    pub series_id: String,
    pub series_title: String,
    pub folder: String,
    /// Re-evaluation of the stored held title at now (action is Add).
    pub decision: CandidateMatch,
    pub title: String,
    pub link: String,
}

pub fn feed_url_of<'a>(feeds: &'a [Feed], feed_id: &str) -> Option<&'a str> {
    feeds
        .iter()
        .find(|f| f.id == feed_id)
        .map(|f| f.url.as_str())
}

/// Deterministic owner: monitored series whose title/alias matches and whose
/// `feed_urls` (when non-empty) contain this feed's URL. Ties break by
/// (id, title), so duplicate series covering one release pick one winner.
pub fn owning_series(series: &[Series], feed_url: Option<&str>, title: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, s) in series.iter().enumerate() {
        if !s.monitored {
            continue;
        }
        if !s.feed_urls.is_empty() {
            let url = feed_url.unwrap_or("");
            if !s.feed_urls.iter().any(|u| u == url) {
                continue;
            }
        }
        if !title_matches_series(s, title) {
            continue;
        }
        let better = match best {
            None => true,
            Some(b) => {
                (s.id.as_str(), s.title.as_str())
                    < (series[b].id.as_str(), series[b].title.as_str())
            }
        };
        if better {
            best = Some(i);
        }
    }
    best
}

/// Plan one feed item: `None` means no monitored series owns it and the
/// legacy feed-filter path stays responsible. A plan with action Ignore or
/// Hold still means owned: the item must not fall through to legacy intake.
pub fn plan_for_item(
    series: &[Series],
    feeds: &[Feed],
    item: &NewLink,
    now: u64,
) -> Option<SeriesPlan> {
    let feed_url = feed_url_of(feeds, &item.feed_id).unwrap_or("").to_owned();
    let idx = owning_series(series, Some(&feed_url), &item.title)?;
    let s = &series[idx];
    let decision = evaluate_candidate(s, &item.title, now);
    Some(SeriesPlan {
        series_index: idx,
        series_id: s.id.clone(),
        series_title: s.title.clone(),
        folder: s.folder.clone(),
        decision,
        item_key: item.key.clone(),
        item_title: item.title.clone(),
        item_link: item.link.clone(),
        feed_id: item.feed_id.clone(),
        feed_url,
    })
}

/// Holds whose wait ended (`pending_upgrade_until <= now`) with a stored held
/// title/link and no download yet. One plan per distinct held title, with keys
/// pinned to the stored hold entries: re-evaluating the title can key it
/// differently when a later episode advanced the absolute-number season hint,
/// and following the drifted keys would fork the episode identity (or loop
/// back into Hold and rot). Anything the profile now rejects (Ignore) stays
/// put. Deterministic order: series by (id, title), titles sorted.
pub fn expired_hold_plans(series: &[Series], now: u64) -> Vec<HoldPlan> {
    use std::collections::BTreeMap;
    let mut order: Vec<usize> = (0..series.len()).collect();
    order.sort_by(|&a, &b| {
        (series[a].id.as_str(), series[a].title.as_str())
            .cmp(&(series[b].id.as_str(), series[b].title.as_str()))
    });
    let mut out = Vec::new();
    for idx in order {
        let s = &series[idx];
        if !s.monitored {
            continue;
        }
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, st) in &s.episodes {
            if !st.job_id.is_empty() {
                continue;
            }
            if !st.pending_upgrade_until.is_none_or(|u| now >= u) {
                continue;
            }
            let (Some(title), Some(link)) = (st.held_title.as_ref(), st.held_link.as_ref()) else {
                continue;
            };
            if title.trim().is_empty() || link.trim().is_empty() {
                continue;
            }
            groups.entry(title.clone()).or_default().push(k.clone());
        }
        for (title, mut keys) in groups {
            keys.sort();
            let link = s.episodes[&keys[0]].held_link.clone().unwrap_or_default();
            let decided = evaluate_candidate(s, &title, now);
            if decided.action == crate::series::JobAction::Ignore {
                continue;
            }
            let Some(episodes) = keys.iter().map(|k| parse_episode_key(k)).collect() else {
                continue;
            };
            out.push(HoldPlan {
                series_index: idx,
                series_id: s.id.clone(),
                series_title: s.title.clone(),
                folder: s.folder.clone(),
                decision: CandidateMatch {
                    keys,
                    episodes,
                    parsed: decided.parsed,
                    action: crate::series::JobAction::Add,
                    reason: "hold-expired".to_owned(),
                },
                title,
                link,
            });
        }
    }
    out
}

/// Inverse of [`crate::series::episode_key`]: `S02E07` -> (Some(2), 7),
/// `E07` -> (None, 7).
fn parse_episode_key(key: &str) -> Option<(Option<u32>, u32)> {
    if let Some(rest) = key.strip_prefix('S') {
        let (s, e) = rest.split_once('E')?;
        Some((Some(s.parse().ok()?), e.parse().ok()?))
    } else {
        Some((None, key.strip_prefix('E')?.parse().ok()?))
    }
}

/// Record a downloaded held episode. Besides the normal Add bookkeeping this
/// drops stale job-empty entries for the same held title that the fresh
/// evaluation keyed differently (absolute-number season-hint drift when a
/// later episode advanced `last_episode`), so the same episode is never
/// scheduled twice.
pub fn complete_hold_download(
    series: &mut Series,
    decision: &CandidateMatch,
    job_id: &str,
    title: &str,
    link: &str,
    now: u64,
) {
    record_episode(series, decision, job_id, title, link, now);
    let keys: HashSet<&str> = decision.keys.iter().map(String::as_str).collect();
    series.episodes.retain(|k, st| {
        !(st.job_id.is_empty()
            && st.held_title.as_deref() == Some(title)
            && !keys.contains(k.as_str()))
    });
}

/// NewLinks approved by Follow preview and still waiting for intake.
pub fn follow_queue_links(series: &[Series], feeds: &[Feed]) -> Vec<NewLink> {
    let mut out = Vec::new();
    for s in series.iter().filter(|s| s.monitored) {
        for p in &s.follow_queue {
            if !feeds.iter().any(|f| f.id == p.feed_id) {
                continue;
            }
            out.push(NewLink {
                feed_id: p.feed_id.clone(),
                link: p.link.clone(),
                title: p.title.clone(),
                key: p.key.clone(),
                time: p.time,
            });
        }
    }
    out
}

/// Drop approved Follow links whose feed no longer exists, so orphans do not
/// stay queued forever. Returns indexes of series that changed.
pub fn prune_orphan_follow_queue(series: &mut [Series], feeds: &[Feed]) -> Vec<usize> {
    let mut dirty = Vec::new();
    for (i, s) in series.iter_mut().enumerate() {
        let before = s.follow_queue.len();
        s.follow_queue
            .retain(|p| feeds.iter().any(|f| f.id == p.feed_id));
        if s.follow_queue.len() != before {
            dirty.push(i);
        }
    }
    dirty
}

/// Drop follow-queue entries that were handled (or are no longer needed).
/// Returns indexes of series that changed so the caller can save them.
pub fn clear_follow_queue(series: &mut [Series], done: &HashSet<(String, String)>) -> Vec<usize> {
    let mut dirty = Vec::new();
    for (i, s) in series.iter_mut().enumerate() {
        let before = s.follow_queue.len();
        s.follow_queue
            .retain(|p| !done.contains(&(p.feed_id.clone(), p.key.clone())));
        if s.follow_queue.len() != before {
            dirty.push(i);
        }
    }
    dirty
}

/// Cached releases that a just-followed show should download: every cached
/// item the show owns, on the feeds it follows, that `pending` does not
/// already carry. Clears `backfill` on each series it handled and returns
/// their indexes so the caller can save them.
pub fn backfill_links(
    series: &mut [Series],
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    pending: &[NewLink],
) -> (Vec<NewLink>, Vec<usize>) {
    let mut out: Vec<NewLink> = Vec::new();
    let mut cleared = Vec::new();
    let flagged: Vec<usize> = series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.backfill && s.monitored)
        .map(|(i, _)| i)
        .collect();
    if flagged.is_empty() {
        return (out, cleared);
    }
    for (feed_id, entries) in caches {
        let Some(feed) = feeds.iter().find(|f| &f.id == feed_id) else {
            continue;
        };
        for entry in entries {
            let Some(owner) = owning_series(series, Some(&feed.url), &entry.title) else {
                continue;
            };
            if !flagged.contains(&owner) {
                continue;
            }
            let taken = |l: &NewLink| l.feed_id == *feed_id && l.key == entry.key;
            if pending.iter().any(taken) || out.iter().any(taken) {
                continue;
            }
            out.push(NewLink {
                feed_id: feed_id.clone(),
                link: entry.link.clone(),
                title: entry.title.clone(),
                key: entry.key.clone(),
                time: entry.time,
            });
        }
    }
    for i in flagged {
        series[i].backfill = false;
        cleared.push(i);
    }
    (out, cleared)
}
