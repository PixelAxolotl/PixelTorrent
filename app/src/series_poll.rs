//! Series matching for the RSS poll worker: pure planning helpers.
//!
//! No network, no locks. The worker (`main.rs`) owns fetching bytes and all
//! engine/store mutation; this module only decides which feed items belong to
//! which monitored series and which expired holds need downloading.

use crate::rss::NewLink;
use crate::series::{
    evaluate_candidate, record_episode, title_matches_series, CandidateMatch, Series,
};
use crate::store::{CachedEntry, Feed, Store, StoreError};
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

/// Re-apply user profile edits made while a poll was running: when the stored
/// show's profile or preset link differs from the snapshot the poll started
/// from, copy both into the poll's working copy before it is saved.
pub fn merge_user_profile(snapshot: &Series, stored: &Series, working: &mut Series) {
    if stored.profile != snapshot.profile || stored.preset_id != snapshot.preset_id {
        working.profile = stored.profile.clone();
        working.preset_id = stored.preset_id.clone();
    }
}

/// The feeds and shows a poll decides on once it holds the locks again.
pub struct Current {
    pub feeds: Vec<Feed>,
    /// The shows as stored now, which the final save merges against.
    pub snapshot: Vec<Series>,
    /// The same shows with the poll's own changes so far on top.
    pub working: Vec<Series>,
}

impl Current {
    pub fn has_feed(&self, id: &str) -> bool {
        self.feeds.iter().any(|f| f.id == id)
    }
}

/// The downloads run unlocked, so a show or feed may have been removed or
/// edited since `snapshot` was taken: judge releases and holds on these.
pub fn reload_current(
    store: &Store,
    snapshot: &[Series],
    working: &[Series],
) -> Result<Current, StoreError> {
    let feeds = store.load_feeds()?;
    let stored = store.load_series()?;
    let working = stored
        .iter()
        .map(|now| {
            let before = snapshot.iter().find(|s| s.id == now.id);
            let mine = working.iter().find(|s| s.id == now.id);
            before
                .zip(mine)
                .and_then(|(before, mine)| poll_save_series(before, Some(now), mine))
                .unwrap_or_else(|| now.clone())
        })
        .collect();
    Ok(Current {
        feeds,
        snapshot: stored,
        working,
    })
}

/// The show to persist for one dirty poll working copy: `None` when the show
/// no longer exists in the store (deleted meanwhile, e.g. by a restore —
/// never resurrect it). Otherwise only what the poll itself changed,
/// compared against the snapshot it started from, is merged onto the latest
/// stored show: episode keys it added or changed (and keys it removed that
/// the stored show still holds untouched), `last_episode` only ever moving
/// forward from the stored value, follow-queue entries it consumed removed
/// from the stored queue, and `backfill` cleared only when the poll cleared
/// it and the stored follow choice is unchanged. Everything else is the
/// stored show's, so edits made during the poll survive.
pub fn poll_save_series(
    snapshot: &Series,
    stored: Option<&Series>,
    working: &Series,
) -> Option<Series> {
    let stored = stored?;
    let mut out = stored.clone();
    for (key, snap_ep) in &snapshot.episodes {
        match working.episodes.get(key) {
            Some(w_ep) if w_ep != snap_ep => {
                out.episodes.insert(key.clone(), w_ep.clone());
            }
            Some(_) => {}
            None => {
                if out.episodes.get(key) == Some(snap_ep) {
                    out.episodes.remove(key);
                }
            }
        }
    }
    for (key, w_ep) in &working.episodes {
        if !snapshot.episodes.contains_key(key) {
            out.episodes.insert(key.clone(), w_ep.clone());
        }
    }
    if working.last_episode != snapshot.last_episode {
        if let Some(w) = working.last_episode {
            let rank = |p: (Option<u32>, u32)| (p.0.unwrap_or(0), p.1);
            if out.last_episode.is_none_or(|cur| rank(w) > rank(cur)) {
                out.last_episode = Some(w);
            }
        }
    }
    // Consumed means the exact entry (feed, key, link, title) left the
    // queue: a replacement under the same feed and key survives.
    fn key_of(p: &crate::series::PendingRelease) -> (&str, &str, &str, &str) {
        (
            p.feed_id.as_str(),
            p.key.as_str(),
            p.link.as_str(),
            p.title.as_str(),
        )
    }
    let consumed: std::collections::HashSet<(&str, &str, &str, &str)> = snapshot
        .follow_queue
        .iter()
        .filter(|p| !working.follow_queue.iter().any(|q| key_of(q) == key_of(p)))
        .map(key_of)
        .collect();
    if !consumed.is_empty() {
        out.follow_queue.retain(|p| !consumed.contains(&key_of(p)));
    }
    let follow_choice_same = stored.follow_start == snapshot.follow_start
        && stored.follow_from == snapshot.follow_from
        && stored.follow_after == snapshot.follow_after;
    if snapshot.backfill && !working.backfill && follow_choice_same {
        out.backfill = false;
    }
    merge_user_profile(snapshot, stored, &mut out);
    Some(out)
}

/// The snapshot a poll should merge against after its early queue/backfill
/// save: what is really on disk now (those edits may have failed to save),
/// falling back to the pre-save load when the reload itself fails.
pub fn reload_poll_snapshot(store: &Store, before_early: Vec<Series>) -> Vec<Series> {
    store.load_series().unwrap_or(before_early)
}

/// Shows the poll's final save must write: shows whose early save failed
/// (their queue/backfill changes are still only in the working copy) plus
/// shows intake changed, deduplicated in that order. With no failures, no
/// intake changes and nothing ready or held, the result is empty and no
/// final save runs at all.
pub fn final_save_ids(
    failed_early_ids: &[String],
    dirty_ids: &[String],
    ready_or_holds: bool,
) -> Vec<String> {
    if failed_early_ids.is_empty() && dirty_ids.is_empty() && !ready_or_holds {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for id in failed_early_ids.iter().chain(dirty_ids.iter()) {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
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
