//! Series matching for the RSS poll worker: pure planning helpers.
//!
//! No network, no locks. The worker (`feed_poll.rs`) owns fetching bytes and all
//! engine/store mutation; this module only decides which feed items belong to
//! which monitored series and which expired holds need downloading.

use crate::decisions::explain_reason;
use crate::history::EpisodeRecord;
use crate::missing::{
    episode_coverage, failure_is_permanent, finish_explicit_success, note_request_failure,
    saved_job_action, EpisodeCoverage, JobSnap, SavedJobAction,
};
use crate::rss::NewLink;
use crate::rules::DownloadRule;
use crate::series::{
    evaluate_candidate, evaluate_candidate_explicit, pack_key, record_episode,
    title_matches_series, CandidateMatch, ExplicitRequest, ExplicitState, JobAction,
    PendingRelease, Series,
};
use crate::store::{CachedEntry, Feed, Store, StoreError};
use std::collections::{HashMap, HashSet};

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

/// What a poll decides on once it holds the locks again.
pub struct Current {
    pub feeds: Vec<Feed>,
    pub rules: Vec<DownloadRule>,
    pub working: Vec<Series>,
    /// Shows changed by reapplying failed early saves; they must be saved.
    pub early_changed: Vec<usize>,
}

impl Current {
    pub fn has_feed(&self, id: &str) -> bool {
        self.feeds.iter().any(|f| f.id == id)
    }
}

/// The downloads run unlocked, so a show, feed or rule may have been removed
/// or edited since `snapshot` was taken: judge releases and holds on these.
/// Without `rules_ok` no feed was fetched, and shows go on without rules.
pub fn reload_current(
    store: &Store,
    snapshot: &[Series],
    series_list: &[Series],
    failed_early_ids: &[String],
    rules_ok: bool,
) -> Result<Current, StoreError> {
    let (working, early_changed) =
        begin_poll_phase(store, snapshot, series_list, failed_early_ids)?;
    Ok(Current {
        feeds: store.load_feeds()?,
        rules: if rules_ok {
            store.load_rules()?
        } else {
            Vec::new()
        },
        working,
        early_changed,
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
/// Start of a poll's locked phase: the only show versions used from here
/// on are loaded fresh from disk (quality, folder, skips, requests,
/// followed/removed shows all as stored now). For shows whose early
/// queue/backfill save failed, that poll's early changes are reapplied
/// onto the fresh copy via `poll_save_series` (baseline `snapshot`,
/// stored = fresh, working = the pre-fetch copy). Returns the working
/// copy and the indexes changed by the reapplication (they must be saved
/// at the end even if intake leaves them untouched). A show no longer
/// stored is not processed at all.
pub fn begin_poll_phase(
    store: &Store,
    snapshot: &[Series],
    series_list: &[Series],
    failed_early_ids: &[String],
) -> Result<(Vec<Series>, Vec<usize>), crate::store::StoreError> {
    let mut working = store.load_series()?;
    let mut early_changed = Vec::new();
    for id in failed_early_ids {
        let (Some(snap), Some(wcopy)) = (
            snapshot.iter().find(|s| &s.id == id),
            series_list.iter().find(|s| &s.id == id),
        ) else {
            continue;
        };
        let Some(widx) = working.iter().position(|s| &s.id == id) else {
            continue;
        };
        let fresh_backfill = working[widx].backfill;
        if let Some(merged) = poll_save_series(snap, Some(&working[widx]), wcopy) {
            working[widx] = merged;
            // Backfill clears in the locked phase for scanned shows;
            // the reapply must not clear it.
            working[widx].backfill = fresh_backfill;
            early_changed.push(widx);
        }
    }
    Ok((working, early_changed))
}

/// Persist the indexed shows as they are. Returns problem lines.
pub fn save_poll_shows(store: &Store, shows: &[Series], indices: &[usize]) -> Vec<String> {
    let mut problems = Vec::new();
    for &i in indices {
        if let Err(e) = store.upsert_series(&shows[i]) {
            problems.push(format!("series: save: {e}"));
        }
    }
    problems
}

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

/// Whether the explicit-request phase must run at all: any explicit
/// request (queued or failed) exists. Failed-only lists still enter the
/// phase so satisfied requests get dropped and saved.
pub fn requests_pending_phase(shows: &[Series]) -> bool {
    shows.iter().any(|s| !s.explicit_requests.is_empty())
}

/// Decision for one explicit request, evaluated against the requesting
/// show only: the stored title is judged with just the follow boundary,
/// a user skip, and the wait hold lifted for the requested episode. Works
/// for unmonitored shows too — an explicit choice is not automatic intake.
pub fn plan_explicit_request(
    series: &Series,
    request: &ExplicitRequest,
    now: u64,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
) -> CandidateMatch {
    let pair = parse_episode_key(&request.episode_key).or_else(|| {
        request
            .episode_key
            .strip_prefix('S')
            .and_then(|r| r.strip_suffix("PACK"))
            .and_then(|s| s.parse::<u32>().ok())
            .map(|s| (Some(s), crate::rss::SEASON_ONLY))
    });
    match pair {
        Some(pair) => {
            let replaceable = matches!(
                episode_coverage(series, records, jobs, &request.episode_key),
                EpisodeCoverage::Failed { .. } | EpisodeCoverage::Removed | EpisodeCoverage::Held
            );
            let pack_removed = pair.0.is_some_and(|s| {
                episode_coverage(series, records, jobs, &pack_key(s)) == EpisodeCoverage::Removed
            });
            evaluate_candidate_explicit(
                series,
                &request.title,
                now,
                pair,
                replaceable,
                pack_removed,
                &|key| {
                    matches!(
                        episode_coverage(series, records, jobs, key),
                        EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress
                    )
                },
            )
        }
        None => CandidateMatch {
            keys: Vec::new(),
            episodes: Vec::new(),
            parsed: crate::release::parse(&request.title),
            action: crate::series::JobAction::Ignore,
            reason: "no-episode".to_owned(),
        },
    }
}

fn request_slot<'a>(
    shows: &'a mut [Series],
    idx: usize,
    req: &ExplicitRequest,
) -> Option<&'a mut ExplicitRequest> {
    shows[idx]
        .explicit_requests
        .iter_mut()
        .find(|r| r.episode_key == req.episode_key && r.link == req.link)
}

/// Intake callback for the explicit phase: add one release for a show,
/// returning the job (and its immediate error, if it is already Error).
pub type ExplicitAdder<'a> =
    dyn FnMut(&Series, &ExplicitRequest, Option<&[u8]>) -> Result<AddedJob, String> + 'a;

/// Result of adding one explicit release through the worker's intake.
#[derive(Debug, Clone)]
pub struct AddedJob {
    pub job_id: String,
    /// Set when the just-added (or already-present) job is already in
    /// Error: treated as a failure, never as success.
    pub immediate_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExplicitAdded {
    pub series_index: usize,
    pub episode_key: String,
    pub feed_id: String,
    pub title: String,
    pub link: String,
    pub job_id: String,
    pub decision: CandidateMatch,
}

#[derive(Debug, Clone)]
pub struct ExplicitFailed {
    pub series_index: usize,
    pub episode_key: String,
    pub feed_id: String,
    pub title: String,
    pub link: String,
    pub reason_code: String,
    pub reason_text: String,
}

/// What the explicit-request phase of a poll did. `consumed` holds
/// (series_id, episode_key, feed_id, link) for requests the phase really
/// processed (downloaded, terminally failed, or dropped as covered);
/// `deferred` holds (series_id, episode_key) waiting for a torrent file.
#[derive(Debug, Default)]
pub struct ExplicitPhaseOutcome {
    pub added: Vec<ExplicitAdded>,
    pub failed: Vec<ExplicitFailed>,
    pub consumed: HashSet<(String, String, String, String)>,
    pub dirty: HashSet<usize>,
    pub deferred: Vec<(String, String)>,
}

fn decision_covers(decision: &CandidateMatch, request: &ExplicitRequest) -> bool {
    if decision.keys.iter().any(|k| k == &request.episode_key) {
        return true;
    }
    let season = parse_episode_key(&request.episode_key)
        .and_then(|(s, _)| s)
        .or_else(|| {
            request
                .episode_key
                .strip_prefix('S')
                .and_then(|r| r.strip_suffix("PACK"))
                .and_then(|s| s.parse::<u32>().ok())
        });
    season.is_some_and(|s| decision.keys.iter().any(|k| k == &pack_key(s)))
}

/// The whole decision phase for explicit requests in one poll. Input:
/// the freshly reloaded shows, prefetched torrent bytes by link, links
/// whose fetch failed (link → permanent), the history records and the
/// engine job snapshot (the one coverage rule), and an add callback
/// riding the normal intake. Requests are processed per show, in list
/// order, before automatic intake: a request (queued or failed) whose
/// episode is now downloaded or in progress is dropped, a deferred
/// (not yet fetched) request stays queued untouched, and a decision that
/// does not cover the saved episode fails the request with a reason.
pub fn process_explicit_requests(
    shows: &mut [Series],
    prefetched: &HashMap<String, Vec<u8>>,
    fetch_failed: &HashMap<String, bool>,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    now: u64,
    add: &mut ExplicitAdder<'_>,
) -> ExplicitPhaseOutcome {
    let mut outcome = ExplicitPhaseOutcome::default();
    for idx in 0..shows.len() {
        let series_id = shows[idx].id.clone();
        let series_title = shows[idx].title.clone();
        let reqs: Vec<ExplicitRequest> = shows[idx].explicit_requests.clone();
        for req in reqs {
            let consumed_key = (
                series_id.clone(),
                req.episode_key.clone(),
                req.feed_id.clone(),
                req.link.clone(),
            );
            if matches!(
                episode_coverage(&shows[idx], records, jobs, &req.episode_key),
                EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress
            ) {
                shows[idx]
                    .explicit_requests
                    .retain(|r| !(r.episode_key == req.episode_key && r.link == req.link));
                outcome.consumed.insert(consumed_key);
                outcome.dirty.insert(idx);
                continue;
            }
            if req.state != ExplicitState::Queued {
                continue;
            }
            // Saved-job actions are decided before any fetching: a job
            // queued/running/finished already satisfies the request (link
            // the episode to it if needed), a paused job drops it.
            match saved_job_action(&req.failed_job_id, jobs) {
                SavedJobAction::Satisfied => {
                    // Never link by job id alone: evaluate normally first.
                    // Only a covering decision records the chosen release
                    // completely against the existing job; otherwise the
                    // request fails with the reason.
                    let decision = plan_explicit_request(&shows[idx], &req, now, records, jobs);
                    if matches!(decision.action, JobAction::Add | JobAction::Upgrade)
                        && decision_covers(&decision, &req)
                    {
                        record_episode(
                            &mut shows[idx],
                            &decision,
                            &req.failed_job_id.clone(),
                            &req.title,
                            &req.link,
                            now,
                        );
                        let mark_key = if shows[idx].episodes.contains_key(&req.episode_key) {
                            req.episode_key.clone()
                        } else {
                            decision
                                .keys
                                .iter()
                                .find(|k| k.ends_with("PACK"))
                                .cloned()
                                .unwrap_or_else(|| req.episode_key.clone())
                        };
                        if let Some(st) = shows[idx].episodes.get_mut(&mark_key) {
                            st.explicit_choice = true;
                        }
                        finish_explicit_success(&mut shows[idx], &req.episode_key);
                        outcome.consumed.insert(consumed_key);
                        outcome.dirty.insert(idx);
                        outcome.added.push(ExplicitAdded {
                            series_index: idx,
                            episode_key: req.episode_key.clone(),
                            feed_id: req.feed_id.clone(),
                            title: req.title.clone(),
                            link: req.link.clone(),
                            job_id: req.failed_job_id.clone(),
                            decision,
                        });
                    } else {
                        let (reason_code, reason_text) =
                            if matches!(decision.action, JobAction::Add | JobAction::Upgrade) {
                                (
                                    "episode-mismatch".to_owned(),
                                    "This release does not contain the requested episode."
                                        .to_owned(),
                                )
                            } else {
                                (
                                    decision.reason.clone(),
                                    explain_reason(
                                        &decision.reason,
                                        &req.title,
                                        None,
                                        Some(&series_title),
                                    ),
                                )
                            };
                        if let Some(slot) = request_slot(shows, idx, &req) {
                            note_request_failure(
                                slot,
                                true,
                                reason_text.clone(),
                                Some(&req.failed_job_id.clone()),
                            );
                        }
                        outcome.consumed.insert(consumed_key);
                        outcome.dirty.insert(idx);
                        outcome.failed.push(ExplicitFailed {
                            series_index: idx,
                            episode_key: req.episode_key.clone(),
                            feed_id: req.feed_id.clone(),
                            title: req.title.clone(),
                            link: req.link.clone(),
                            reason_code,
                            reason_text,
                        });
                    }
                    continue;
                }
                SavedJobAction::Drop => {
                    shows[idx]
                        .explicit_requests
                        .retain(|r| !(r.episode_key == req.episode_key && r.link == req.link));
                    outcome.consumed.insert(consumed_key);
                    outcome.dirty.insert(idx);
                    continue;
                }
                SavedJobAction::Resume | SavedJobAction::Readd => {}
            }
            // A saved job in Error resumes without fetching anything.
            let resume_first = saved_job_action(&req.failed_job_id, jobs) == SavedJobAction::Resume;
            let bytes_opt: Option<Option<Vec<u8>>> =
                if resume_first || crate::commands::is_magnet(&req.link) {
                    Some(None)
                } else {
                    prefetched.get(&req.link).map(|b| Some(b.clone()))
                };
            let Some(bytes_opt) = bytes_opt else {
                match fetch_failed.get(&req.link) {
                    Some(&permanent) => {
                        if let Some(slot) = request_slot(shows, idx, &req) {
                            note_request_failure(
                                slot,
                                permanent,
                                if permanent {
                                    "This release is no longer available.".to_owned()
                                } else {
                                    "Could not fetch this release; it will be retried.".to_owned()
                                },
                                None,
                            );
                            if matches!(slot.state, ExplicitState::Failed(_)) {
                                outcome.consumed.insert(consumed_key.clone());
                                outcome.failed.push(ExplicitFailed {
                                    series_index: idx,
                                    episode_key: req.episode_key.clone(),
                                    feed_id: req.feed_id.clone(),
                                    title: req.title.clone(),
                                    link: req.link.clone(),
                                    reason_code: "torrent-fetch-failed".to_owned(),
                                    reason_text: "Could not fetch this release.".to_owned(),
                                });
                            }
                        }
                        outcome.dirty.insert(idx);
                    }
                    None => outcome
                        .deferred
                        .push((series_id.clone(), req.episode_key.clone())),
                }
                continue;
            };
            let decision = plan_explicit_request(&shows[idx], &req, now, records, jobs);
            if !matches!(decision.action, JobAction::Add | JobAction::Upgrade)
                || !decision_covers(&decision, &req)
            {
                let (reason_code, reason_text) =
                    if matches!(decision.action, JobAction::Add | JobAction::Upgrade) {
                        (
                            "episode-mismatch".to_owned(),
                            "This release does not contain the requested episode.".to_owned(),
                        )
                    } else {
                        (
                            decision.reason.clone(),
                            explain_reason(&decision.reason, &req.title, None, Some(&series_title)),
                        )
                    };
                if let Some(slot) = request_slot(shows, idx, &req) {
                    note_request_failure(slot, true, reason_text.clone(), None);
                }
                outcome.consumed.insert(consumed_key);
                outcome.dirty.insert(idx);
                outcome.failed.push(ExplicitFailed {
                    series_index: idx,
                    episode_key: req.episode_key.clone(),
                    feed_id: req.feed_id.clone(),
                    title: req.title.clone(),
                    link: req.link.clone(),
                    reason_code,
                    reason_text,
                });
                continue;
            }
            if matches!(
                episode_coverage(&shows[idx], records, jobs, &req.episode_key),
                EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress
            ) {
                shows[idx]
                    .explicit_requests
                    .retain(|r| !(r.episode_key == req.episode_key && r.link == req.link));
                outcome.consumed.insert(consumed_key);
                outcome.dirty.insert(idx);
                continue;
            }
            match add(&shows[idx], &req, bytes_opt.as_deref()) {
                Ok(added) if added.immediate_error.is_none() => {
                    record_episode(
                        &mut shows[idx],
                        &decision,
                        &added.job_id,
                        &req.title,
                        &req.link,
                        now,
                    );
                    // Mark this episode as the user's choice so later
                    // automatic upgrades leave it alone.
                    let mark_key = if shows[idx].episodes.contains_key(&req.episode_key) {
                        req.episode_key.clone()
                    } else {
                        decision
                            .keys
                            .iter()
                            .find(|k| k.ends_with("PACK"))
                            .cloned()
                            .unwrap_or_else(|| req.episode_key.clone())
                    };
                    if let Some(st) = shows[idx].episodes.get_mut(&mark_key) {
                        st.explicit_choice = true;
                    }
                    finish_explicit_success(&mut shows[idx], &req.episode_key);
                    outcome.consumed.insert(consumed_key);
                    outcome.dirty.insert(idx);
                    outcome.added.push(ExplicitAdded {
                        series_index: idx,
                        episode_key: req.episode_key.clone(),
                        feed_id: req.feed_id.clone(),
                        title: req.title.clone(),
                        link: req.link.clone(),
                        job_id: added.job_id,
                        decision,
                    });
                }
                Ok(added) => {
                    let text = added.immediate_error.unwrap_or_default();
                    let reason_text = format!("Download failed: {text}");
                    if let Some(slot) = request_slot(shows, idx, &req) {
                        note_request_failure(slot, true, reason_text.clone(), Some(&added.job_id));
                    }
                    outcome.consumed.insert(consumed_key);
                    outcome.dirty.insert(idx);
                    outcome.failed.push(ExplicitFailed {
                        series_index: idx,
                        episode_key: req.episode_key.clone(),
                        feed_id: req.feed_id.clone(),
                        title: req.title.clone(),
                        link: req.link.clone(),
                        reason_code: "add-failed".to_owned(),
                        reason_text,
                    });
                }
                Err(e) => {
                    let permanent = failure_is_permanent(&e);
                    let reason_text = format!("Could not add this release: {e}");
                    if let Some(slot) = request_slot(shows, idx, &req) {
                        note_request_failure(slot, permanent, reason_text.clone(), None);
                        if matches!(slot.state, ExplicitState::Failed(_)) {
                            outcome.consumed.insert(consumed_key.clone());
                            outcome.failed.push(ExplicitFailed {
                                series_index: idx,
                                episode_key: req.episode_key.clone(),
                                feed_id: req.feed_id.clone(),
                                title: req.title.clone(),
                                link: req.link.clone(),
                                reason_code: "add-failed".to_owned(),
                                reason_text,
                            });
                        }
                    }
                    outcome.dirty.insert(idx);
                }
            }
        }
    }
    outcome
}

/// True when a release (judged by everything its title contains: every
/// parsed episode, or its whole season for a pack) covers any episode of
/// `series_id` with a waiting explicit request. The whole release is
/// held back for this poll, unconsumed, so the choice goes first.
pub fn release_covers_waiting(
    parsed: &crate::release::ParsedRelease,
    series_id: &str,
    waiting: &HashSet<(String, String)>,
) -> bool {
    waiting
        .iter()
        .filter(|(sid, _)| sid == series_id)
        .any(|(_, key)| {
            let pair = parse_episode_key(key).or_else(|| {
                key.strip_prefix('S')
                    .and_then(|r| r.strip_suffix("PACK"))
                    .and_then(|s| s.parse::<u32>().ok())
                    .map(|s| (Some(s), crate::rss::SEASON_ONLY))
            });
            match pair {
                Some(pair) => {
                    parsed.season_episodes.contains(&pair)
                        || pair.0.is_some_and(|s| parsed.pack_seasons.contains(&s))
                }
                None => false,
            }
        })
}

/// Queue one held-back cache item exact (feed, key, link, title), unless
/// that exact entry is already queued. Returns whether it was pushed.
pub fn queue_held_back_item(series: &mut Series, item: &NewLink) -> bool {
    let exact = |p: &PendingRelease| {
        (
            p.feed_id.clone(),
            p.key.clone(),
            p.link.clone(),
            p.title.clone(),
        )
    };
    let key = (
        item.feed_id.clone(),
        item.key.clone(),
        item.link.clone(),
        item.title.clone(),
    );
    if series.follow_queue.iter().any(|p| exact(p) == key) {
        return false;
    }
    series.follow_queue.push(PendingRelease {
        feed_id: item.feed_id.clone(),
        title: item.title.clone(),
        link: item.link.clone(),
        key: item.key.clone(),
        time: item.time,
    });
    true
}

/// Clear `backfill` on every scanned show, whatever this poll found:
/// one Follow means one scan. A show followed again during the fetch
/// with another starting point keeps its flag so the next poll scans
/// again. Returns indexes changed (for the dirty set).
pub fn clear_scanned_backfill(
    working: &mut [Series],
    pre_fetch: &[Series],
    scanned_ids: &[String],
) -> Vec<usize> {
    let mut dirty = Vec::new();
    for (i, w) in working.iter_mut().enumerate() {
        if !scanned_ids.iter().any(|id| id == &w.id) || !w.backfill {
            continue;
        }
        let same_choice = pre_fetch.iter().find(|s| s.id == w.id).is_some_and(|pre| {
            w.follow_start == pre.follow_start
                && w.follow_from == pre.follow_from
                && w.follow_after == pre.follow_after
        });
        if same_choice {
            w.backfill = false;
            dirty.push(i);
        }
    }
    dirty
}

/// True when every episode of an automatic plan belongs to `series_id`
/// and was already delivered by an explicit choice, or is deferred behind
/// one waiting for its torrent file, earlier in this poll: the automatic
/// release must not take that episode's place. Keyed per show, so one
/// show's choice never blocks another show's same-numbered episode.
pub fn decision_covered_by(
    decision: &CandidateMatch,
    series_id: &str,
    covered: &HashSet<(String, String)>,
) -> bool {
    !decision.keys.is_empty()
        && decision
            .keys
            .iter()
            .all(|k| covered.contains(&(series_id.to_owned(), k.clone())))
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
            // The title may be read under another key by now, so the skip is
            // also looked up under the stored one. Batches ignore skips.
            let skipped =
                decided.parsed.season_episodes.len() == 1 && s.skipped_episodes.contains(&keys[0]);
            if skipped || decided.action == crate::series::JobAction::Ignore {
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

/// What to do with an item that no show owns any more at decision time
/// (removed, paused, or out of feed scope during the fetch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnownedAction {
    /// Offer it to the normal filter rules, exactly as unowned items.
    LegacyRules,
    /// Follow-only work (queue/backfill) with no matching rule: drop it.
    DropHandled,
    /// Live item with no matching rule: leave it undecided (unstaged in
    /// the worker) so it is considered again next poll.
    DropUnstaged,
}

pub fn unowned_item_action(
    was_owned: bool,
    has_matching_rule: bool,
    follow_only: bool,
) -> UnownedAction {
    if !was_owned || has_matching_rule {
        UnownedAction::LegacyRules
    } else if follow_only {
        UnownedAction::DropHandled
    } else {
        UnownedAction::DropUnstaged
    }
}

/// The worker's derivation, shared with tests. Was-owned is judged on the
/// pre-fetch shows and feeds, because a feed's URL may be edited meanwhile;
/// a live item is never Follow-only.
pub fn unowned_action_for(
    followed: &[Series],
    fetch_feeds: &[Feed],
    item: &NewLink,
    live_keys: &HashSet<(String, String)>,
    follow_only_keys: &HashSet<(String, String)>,
    has_matching_rule: bool,
) -> UnownedAction {
    let key = (item.feed_id.clone(), item.key.clone());
    let was_owned = owning_series(
        followed,
        Some(feed_url_of(fetch_feeds, &item.feed_id).unwrap_or("")),
        &item.title,
    )
    .is_some();
    unowned_item_action(
        was_owned,
        has_matching_rule,
        follow_only_keys.contains(&key) && !live_keys.contains(&key),
    )
}

/// Drop follow-queue entries exactly handled this poll: feed, key, link
/// and title must all match the entry that was handled, so a replacement
/// queued during the fetch (same feed and key, new link) stays queued.
/// Returns indexes of series that changed so the caller can save them.
pub fn clear_follow_queue_exact(
    series: &mut [Series],
    done: &HashSet<(String, String, String, String)>,
) -> Vec<usize> {
    let mut dirty = Vec::new();
    for (i, s) in series.iter_mut().enumerate() {
        let before = s.follow_queue.len();
        s.follow_queue.retain(|p| {
            !done.contains(&(
                p.feed_id.clone(),
                p.key.clone(),
                p.link.clone(),
                p.title.clone(),
            ))
        });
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
