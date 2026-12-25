//! Missing-episode detection for followed shows: gaps between known
//! episodes, matched against cached feed releases. Pure: no I/O, no locks.
//! `main.rs` snapshots series/feeds/caches/history, then calls in here.

use crate::commands::CmdError;
use crate::decisions::explain_reason;
use crate::following::{release_rank, ALREADY_OUT};
use crate::history::EpisodeRecord;
use crate::release;
use crate::series::{
    episode_key, evaluate_candidate, follow_boundary_allows, pack_key, title_matches_series,
    CandidateMatch, EpisodeState, ExplicitRequest, ExplicitState, FollowStart, JobAction, Series,
};
use crate::store::{CachedEntry, EpisodeHistoryEntry, Feed, Store};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingStatus {
    Available,
    Unavailable,
    Rejected,
    Skipped,
    /// Held for a better release: shown with its choices, never counted.
    Waiting,
    /// The recorded job was removed before it finished; counts as missing.
    Removed,
    /// The recorded download's job is in Error with no completion.
    Failed,
    /// A later upgrade attempt is in Error; the earlier download stands.
    FailedUpgrade,
}

impl MissingStatus {
    /// Whether an episode in this state counts as missing.
    fn counts(&self) -> bool {
        !matches!(
            self,
            Self::Skipped | Self::Waiting | Self::Failed | Self::FailedUpgrade
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    UserSkipped,
    BeforeFollowStart,
    SeasonNotFollowed,
    MixedNumbering,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingRelease {
    pub feed_id: String,
    pub feed_url: String,
    pub title: String,
    pub link: String,
    pub key: String,
    pub time: u64,
    /// Extra fact the user should know before picking it (e.g. a pack
    /// also contains a season already downloaded). Empty when none.
    pub note: String,
    /// Whether Download may be offered for this release at all (a held
    /// release the current settings reject is listed, not offered).
    pub can_download: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingEpisode {
    pub season: Option<u32>,
    pub episode: u32,
    pub key: String,
    pub label: String,
    pub status: MissingStatus,
    pub skip_reason: Option<SkipReason>,
    pub releases: Vec<MissingRelease>,
    pub explanation: String,
    /// An explicit download for this episode is queued for the next poll.
    pub queued_request: bool,
    /// An explicit download for this episode failed for good: plain reason.
    pub failed_request: Option<String>,
    /// Job id of the recorded download currently in Error, if any.
    pub failed_job: Option<String>,
    /// Title of the failed release (job or request), for button labels.
    pub failed_title: String,
}

impl MissingEpisode {
    pub fn is_pack(&self) -> bool {
        self.episode == crate::rss::SEASON_ONLY
    }

    /// Skipping the row of a removed pack only dismisses it: a skip never
    /// holds back packs, and never other keys.
    pub fn can_skip(&self) -> bool {
        !self.is_pack() || matches!(self.status, MissingStatus::Removed | MissingStatus::Skipped)
    }
}

/// Snapshot of one engine job: id, state, and error text when in Error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSnap {
    pub id: String,
    pub state: JobSnapState,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobSnapState {
    Queued,
    Active,
    Checking,
    Paused,
    Done,
    Error,
}

impl From<crate::engine::JobState> for JobSnapState {
    fn from(state: crate::engine::JobState) -> Self {
        match state {
            crate::engine::JobState::Queued => JobSnapState::Queued,
            crate::engine::JobState::Active => JobSnapState::Active,
            crate::engine::JobState::Checking => JobSnapState::Checking,
            // Held for lost files: the torrent's own menu offers the fix.
            crate::engine::JobState::Paused
            | crate::engine::JobState::Missing
            | crate::engine::JobState::PartlyMissing => JobSnapState::Paused,
            crate::engine::JobState::Done => JobSnapState::Done,
            crate::engine::JobState::Error => JobSnapState::Error,
        }
    }
}

/// Snapshot every engine job for the coverage/queue decisions.
pub fn jobs_snapshot(jobs: &[crate::engine::Job]) -> Vec<JobSnap> {
    jobs.iter()
        .map(|j| JobSnap {
            id: j.id.clone(),
            state: JobSnapState::from(j.state),
            error: if j.state == crate::engine::JobState::Error {
                j.error.clone()
            } else {
                None
            },
        })
        .collect()
}

/// What to do with a request whose last attempt left a job behind,
/// looked up before fetching anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedJobAction {
    /// Job in Error: resume it, no fetch needed.
    Resume,
    /// Job queued/running/finished: the request is already satisfied.
    Satisfied,
    /// Paused by the user: leave the job alone, drop the request.
    Drop,
    /// Job gone (or none saved): fetch and add the link again.
    Readd,
}

/// After resuming a saved job, read it again: a resume error is the
/// failure reason, and a job straight back in Error fails with its error
/// text. `None` means the job is running clean.
pub fn resume_immediate_error(
    resume_result: Result<(), String>,
    job_after: Option<&JobSnap>,
) -> Option<String> {
    match resume_result {
        Err(e) => Some(e),
        Ok(()) => job_after.and_then(|j| {
            if j.state == JobSnapState::Error {
                j.error.clone().or_else(|| Some("job in error".to_owned()))
            } else {
                None
            }
        }),
    }
}

pub fn saved_job_action(failed_job_id: &str, jobs: &[JobSnap]) -> SavedJobAction {
    if failed_job_id.is_empty() {
        return SavedJobAction::Readd;
    }
    match jobs.iter().find(|j| j.id == failed_job_id) {
        None => SavedJobAction::Readd,
        Some(job) => match job.state {
            JobSnapState::Error => SavedJobAction::Resume,
            JobSnapState::Paused => SavedJobAction::Drop,
            JobSnapState::Queued
            | JobSnapState::Active
            | JobSnapState::Checking
            | JobSnapState::Done => SavedJobAction::Satisfied,
        },
    }
}

/// The whole open/close/action/load sequence for the Episodes dialog, in
/// one testable place. The token changes on every open, close, and
/// accepted refresh; a result applies only while its token is current
/// and its show is still the dialog's show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogGuard {
    token: u64,
    series_id: String,
    open: bool,
}

impl DialogGuard {
    pub fn new() -> Self {
        Self {
            token: 0,
            series_id: String::new(),
            open: false,
        }
    }

    pub fn current(&self) -> u64 {
        self.token
    }

    /// Dialog opened (or reopened) for a show: fresh token.
    pub fn opened(&mut self, series_id: &str) -> u64 {
        self.token += 1;
        self.series_id = series_id.to_owned();
        self.open = true;
        self.token
    }

    /// Dialog closed: fresh token, so in-flight results are dropped.
    pub fn closed(&mut self) -> u64 {
        self.token += 1;
        self.open = false;
        self.token
    }

    /// Reload the open dialog for the same show. `None` when closed or a
    /// different show is current (nothing is claimed or reopened).
    pub fn refresh(&mut self, series_id: &str) -> Option<u64> {
        if self.open && self.series_id == series_id {
            self.token += 1;
            Some(self.token)
        } else {
            None
        }
    }

    /// A finished action may reload only if the token it started with is
    /// still current for the still-open dialog of that show.
    pub fn may_reload(&self, token: u64, series_id: &str) -> bool {
        token == self.token && self.open && self.series_id == series_id
    }

    pub fn result_applies(&self, token: u64, series_id: &str) -> bool {
        token == self.token && self.series_id == series_id
    }

    /// Badge counts apply only under the token they were computed with
    /// and while that show is still selected in the editor.
    pub fn badge_applies(&self, token: u64, selected: Option<&str>, series_id: &str) -> bool {
        token == self.token && selected == Some(series_id)
    }
}

impl Default for DialogGuard {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingResult {
    /// Missing episodes, plus per-season notes for numbering ranges that
    /// could not be listed reliably (other seasons still list).
    Episodes(Vec<MissingEpisode>, Vec<String>),
    Unsure(String),
    Unreadable(String),
}

impl MissingResult {
    /// Episodes currently counting as missing (skipped, waiting and
    /// failed episodes do not count).
    pub fn count(&self) -> usize {
        match self {
            MissingResult::Episodes(list, _) => list.iter().filter(|e| e.status.counts()).count(),
            _ => 0,
        }
    }

    /// Recorded downloads currently in Error with no completion.
    pub fn failed_count(&self) -> usize {
        match self {
            MissingResult::Episodes(list, _) => list
                .iter()
                .filter(|e| e.status == MissingStatus::Failed)
                .count(),
            _ => 0,
        }
    }
}

/// Parse a stored episode key: "S01E03" -> (Some(1), 3), "E03" -> (None, 3),
/// "S01PACK" -> pack marker (None, u32::MAX)-style handled by caller via
/// `parse_pack_key`. Returns None for anything else.
fn parse_episode_key(key: &str) -> Option<(Option<u32>, u32)> {
    let key = key.trim();
    if let Some(rest) = key.strip_prefix('S') {
        let (season, ep) = rest.split_once('E')?;
        Some((Some(season.parse::<u32>().ok()?), ep.parse().ok()?))
    } else if let Some(ep) = key.strip_prefix('E') {
        Some((None, ep.parse().ok()?))
    } else {
        None
    }
}

fn parse_pack_key(key: &str) -> Option<u32> {
    key.trim()
        .strip_prefix('S')
        .and_then(|r| r.strip_suffix("PACK"))
        .and_then(|s| s.parse().ok())
}

fn is_downloaded(st: &EpisodeState) -> bool {
    !st.job_id.is_empty() && st.job_id != ALREADY_OUT
}

fn is_held(st: &EpisodeState) -> bool {
    st.job_id.is_empty()
}

fn is_already_out(st: &EpisodeState) -> bool {
    st.job_id == ALREADY_OUT
}

/// The one coverage rule: what state an episode is in for a show.
/// Any completed record means Downloaded, whatever happened later.
/// Otherwise: InProgress (job alive), Failed (job in Error), Removed
/// (job gone and marked removed-before-finished at removal time), Held,
/// or NotDownloaded. Missing completion data alone never proves a
/// download unfinished: without the removed mark, a gone job that has
/// no completion record still counts as Downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EpisodeCoverage {
    Downloaded,
    InProgress,
    Failed { job_id: String, reason: String },
    Removed,
    Held,
    NotDownloaded,
}

pub fn episode_coverage(
    series: &Series,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    episode_key: &str,
) -> EpisodeCoverage {
    let pack_of = |key: &str| -> Option<String> {
        parse_episode_key(key)
            .and_then(|(s, _)| s)
            .map(pack_key)
            .or_else(|| parse_pack_key(key).map(pack_key))
    };
    let covers = |rec: &EpisodeRecord| {
        rec.episode_keys
            .iter()
            .any(|k| k == episode_key || pack_of(episode_key).as_ref().is_some_and(|pk| k == pk))
    };
    // Any completed record wins, whatever later attempts did.
    let completed_any = records
        .iter()
        .any(|r| r.series_id == series.id && r.completed_at.is_some() && covers(r));
    if completed_any {
        return EpisodeCoverage::Downloaded;
    }
    if !series.has_download(episode_key)
        && parse_episode_key(episode_key).is_some_and(|(s, e)| series.on_disk_has(s, e))
    {
        return EpisodeCoverage::Downloaded;
    }
    // Governing job: the episode's own entry, else its season pack's,
    // else the newest history record covering it.
    let entry = series.episodes.get(episode_key);
    if entry.is_some_and(|st| st.job_id.is_empty() && parse_pack_key(episode_key).is_none()) {
        return EpisodeCoverage::Held;
    }
    let mut job_id: Option<String> =
        entry.and_then(|st| (!st.job_id.is_empty()).then(|| st.job_id.clone()));
    if job_id.is_none() {
        if let Some(pk) = pack_of(episode_key) {
            if let Some(st) = series.episodes.get(&pk) {
                if st.job_id.is_empty() {
                    return EpisodeCoverage::Held;
                }
                if is_downloaded(st) {
                    job_id = Some(st.job_id.clone());
                }
            }
        }
    }
    if job_id.is_none() {
        job_id = records
            .iter()
            .filter(|r| r.series_id == series.id && covers(r))
            .max_by_key(|r| r.added_at)
            .map(|r| r.job_id.clone())
            .filter(|j| !j.is_empty());
    }
    let Some(job_id) = job_id else {
        return EpisodeCoverage::NotDownloaded;
    };
    match jobs.iter().find(|j| j.id == job_id) {
        Some(snap) => match &snap.error {
            Some(reason) => EpisodeCoverage::Failed {
                job_id,
                reason: reason.clone(),
            },
            None => EpisodeCoverage::InProgress,
        },
        None => {
            let removed_marked = records.iter().any(|r| {
                r.series_id == series.id && r.job_id == job_id && r.removed_incomplete && covers(r)
            });
            // Another download of a batch that covers it may still be running.
            let other = records.iter().filter(|r| {
                r.series_id == series.id && r.job_id != job_id && !r.removed_incomplete && covers(r)
            });
            let live: Vec<&JobSnap> = other
                .filter_map(|r| jobs.iter().find(|j| j.id == r.job_id))
                .collect();
            if removed_marked && !live.is_empty() {
                return match live.iter().find(|j| j.error.is_none()) {
                    Some(_) => EpisodeCoverage::InProgress,
                    None => EpisodeCoverage::Failed {
                        job_id: live[0].id.clone(),
                        reason: live[0].error.clone().unwrap_or_default(),
                    },
                };
            }
            if removed_marked {
                EpisodeCoverage::Removed
            } else {
                EpisodeCoverage::Downloaded
            }
        }
    }
}

/// The show follows this feed when its URL list is empty (all feeds) or
/// contains the feed's URL.
fn feed_allowed(series: &Series, feed: &Feed) -> bool {
    series.feed_urls.is_empty() || series.feed_urls.iter().any(|u| u == &feed.url)
}

fn feed_by_id<'a>(feeds: &'a [Feed], feed_id: &str) -> Option<&'a Feed> {
    feeds.iter().find(|f| f.id == feed_id)
}

/// Episodes exactly as a title states them: no season is ever inferred
/// from neighbouring episodes, so numbering evidence cannot drift.
fn raw_episodes(parsed: &release::ParsedRelease) -> Vec<(Option<u32>, u32)> {
    let mut out = parsed.season_episodes.clone();
    out.sort();
    out.dedup();
    out
}

/// Every episode number known for one numbering group (season `None` =
/// absolute). Sources: recorded downloads, history, already-out and held
/// entries, and matching cached releases on the show's feeds.
struct Known {
    /// All known (season, episode) pairs, including held/already-out.
    all: BTreeSet<(Option<u32>, u32)>,
    downloaded: BTreeSet<(Option<u32>, u32)>,
    /// Held (season, episode) pairs: waiting, not missing.
    held: BTreeSet<(Option<u32>, u32)>,
    /// Seasons covered by a downloaded pack.
    downloaded_packs: BTreeSet<u32>,
    held_packs: BTreeSet<u32>,
    already_packs: BTreeSet<u32>,
    /// Pack seasons named by matching cached releases (seasonal evidence,
    /// but not coverage: nothing was downloaded).
    seen_packs: BTreeSet<u32>,
    /// Seasons whose recorded pack job is in Error: season -> job id.
    failed_pack_jobs: BTreeMap<u32, String>,
}

fn collect_known(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    records: &[EpisodeRecord],
    failed_jobs: &HashSet<String>,
) -> Known {
    let mut known = Known {
        all: BTreeSet::new(),
        downloaded: BTreeSet::new(),
        held: BTreeSet::new(),
        downloaded_packs: BTreeSet::new(),
        held_packs: BTreeSet::new(),
        already_packs: BTreeSet::new(),
        seen_packs: BTreeSet::new(),
        failed_pack_jobs: BTreeMap::new(),
    };
    for (key, st) in &series.episodes {
        if let Some(season) = parse_pack_key(key) {
            if is_downloaded(st) && failed_jobs.contains(&st.job_id) {
                known.failed_pack_jobs.insert(season, st.job_id.clone());
            } else if is_downloaded(st) {
                known.downloaded_packs.insert(season);
            } else if is_held(st) {
                known.held_packs.insert(season);
            } else if is_already_out(st) {
                known.already_packs.insert(season);
            }
            continue;
        }
        if let Some(pair) = parse_episode_key(key) {
            known.all.insert(pair);
            if is_downloaded(st) && !failed_jobs.contains(&st.job_id) {
                known.downloaded.insert(pair);
            }
            if is_held(st) {
                known.held.insert(pair);
            }
        }
    }
    for rec in records.iter().filter(|r| r.series_id == series.id) {
        for key in &rec.episode_keys {
            if let Some(season) = parse_pack_key(key) {
                known.downloaded_packs.insert(season);
            } else if let Some(pair) = parse_episode_key(key) {
                known.all.insert(pair);
                known.downloaded.insert(pair);
            }
        }
    }
    for (feed_id, entries) in caches {
        let Some(feed) = feed_by_id(feeds, feed_id) else {
            continue;
        };
        if !feed_allowed(series, feed) {
            continue;
        }
        for entry in entries {
            if !title_matches_series(series, &entry.title) {
                continue;
            }
            let parsed = release::parse(&entry.title);
            for pair in raw_episodes(&parsed) {
                known.all.insert(pair);
            }
            known.seen_packs.extend(parsed.pack_seasons.iter().copied());
        }
    }
    // Files on disk, numbered the way the rest of the show is.
    let seasoned = known.all.iter().any(|(s, _)| s.is_some());
    let absolute = known.all.iter().any(|(s, _)| s.is_none());
    for key in &series.on_disk {
        let Some((season, ep)) = parse_episode_key(key) else {
            continue;
        };
        let season = match season {
            None if seasoned => Some(1),
            Some(1) if absolute && !seasoned => None,
            other => other,
        };
        known.all.insert((season, ep));
        known.downloaded.insert((season, ep));
    }
    known
}

struct EpMatch {
    releases: Vec<MissingRelease>,
    /// Distinct (release title, plain reason) per rejected release.
    rejected: Vec<(String, String)>,
}

/// One cached release judged once per load, so a long missing list does
/// not re-parse and re-evaluate every feed entry for every episode.
struct Cand {
    feed_id: String,
    feed_url: String,
    entry: CachedEntry,
    mapped: Vec<(Option<u32>, u32)>,
    pack_seasons: Vec<u32>,
    decision: CandidateMatch,
}

/// For a multi-season pack: warn about seasons already downloaded, so the
/// user sees it before picking the release. "Already have" follows the
/// same coverage rule as everything else (entries and history records).
fn pack_note(
    series: &Series,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    pack_seasons: &[u32],
    target_season: Option<u32>,
) -> String {
    if pack_seasons.len() < 2 {
        return String::new();
    }
    let mut have: Vec<String> = Vec::new();
    for &s in pack_seasons {
        if Some(s) == target_season {
            continue;
        }
        let prefix = format!("S{s:02}E");
        // A season counts as already have only when an episode in it is
        // Downloaded by the one coverage rule (entries and records).
        // Numbered episodes from both the show and its history records.
        let mut candidates: Vec<String> = series
            .episodes
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for r in records.iter().filter(|r| r.series_id == series.id) {
            for k in &r.episode_keys {
                if k.starts_with(&prefix) && !candidates.contains(k) {
                    candidates.push(k.clone());
                }
            }
        }
        let downloaded = matches!(
            episode_coverage(series, records, jobs, &pack_key(s)),
            EpisodeCoverage::Downloaded
        ) || candidates.iter().any(|k| {
            matches!(
                episode_coverage(series, records, jobs, k),
                EpisodeCoverage::Downloaded
            )
        });
        if downloaded {
            have.push(s.to_string());
        }
    }
    match have.len() {
        0 => String::new(),
        1 => format!(
            "Also contains season {}, which you already have. The whole pack will be downloaded.",
            have[0]
        ),
        _ => format!(
            "Also contains seasons {}, which you already have. The whole pack will be downloaded.",
            have.join(", ")
        ),
    }
}

fn draft_series(series: &Series) -> Series {
    let mut draft = series.clone();
    draft.follow_start = FollowStart::AllCached;
    draft.follow_from = None;
    draft.follow_after = None;
    draft.skipped_episodes.clear();
    draft.seasons = Default::default();
    draft
}

fn build_candidates(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
) -> Vec<Cand> {
    let draft = draft_series(series);
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (feed_id, entries) in caches {
        let Some(feed) = feed_by_id(feeds, feed_id) else {
            continue;
        };
        if !feed_allowed(series, feed) {
            continue;
        }
        for entry in entries {
            if !title_matches_series(series, &entry.title) {
                continue;
            }
            if !seen.insert((feed_id.clone(), entry.key.clone())) {
                continue;
            }
            let parsed = release::parse(&entry.title);
            out.push(Cand {
                feed_id: feed_id.clone(),
                feed_url: feed.url.clone(),
                mapped: raw_episodes(&parsed),
                pack_seasons: parsed.pack_seasons.clone(),
                decision: evaluate_candidate(&draft, &entry.title, 0),
                entry: entry.clone(),
            });
        }
    }
    out
}

/// Releases for `pair` from candidates indexed by episode/pack (built
/// once per load), plus a rejection reason per rejected release (never
/// presented as the only reason when they differ). `judge_unseen` treats
/// a held or failed episode as unseen so its alternatives can be chosen.
fn match_for(
    series: &Series,
    cands: &[Cand],
    indices: &[usize],
    pair: (Option<u32>, u32),
    judge_unseen: bool,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
) -> EpMatch {
    let held_draft = judge_unseen.then(|| {
        let mut d = draft_series(series);
        d.episodes.remove(&episode_key(pair.0, pair.1));
        // Its season's pack is just as unfinished, or this would not be asked.
        if let Some(season) = pair.0 {
            d.episodes.remove(&pack_key(season));
        }
        d
    });
    let mut releases: Vec<MissingRelease> = Vec::new();
    let mut rejected_ranked: Vec<(u32, String, String)> = Vec::new();
    for &ci in indices {
        let cand = &cands[ci];
        let pack_covers = pair.0.is_some_and(|s| cand.pack_seasons.contains(&s));
        let decision = match &held_draft {
            Some(d) => evaluate_candidate(d, &cand.entry.title, 0),
            None => cand.decision.clone(),
        };
        let accepted = (matches!(
            decision.action,
            JobAction::Add | JobAction::Hold | JobAction::Upgrade
        ) && (decision.episodes.contains(&pair) || pack_covers))
            || (pack_covers
                && decision.action == JobAction::Ignore
                && decision.reason == "season-covered");
        if accepted {
            releases.push(MissingRelease {
                feed_id: cand.feed_id.clone(),
                feed_url: cand.feed_url.clone(),
                title: cand.entry.title.clone(),
                link: cand.entry.link.clone(),
                key: cand.entry.key.clone(),
                time: cand.entry.time,
                note: pack_note(series, records, jobs, &cand.pack_seasons, pair.0),
                can_download: true,
            });
        } else if decision.action == JobAction::Ignore {
            // Refused for any reason counts as "in your feeds but not
            // eligible"; only zero covering releases is "not in your feeds".
            rejected_ranked.push((
                release_rank(&cand.entry.title),
                cand.entry.title.clone(),
                explain_reason(
                    &decision.reason,
                    &cand.entry.title,
                    None,
                    Some(&series.title),
                ),
            ));
        }
    }
    releases.sort_by(|a, b| {
        release_rank(&b.title)
            .cmp(&release_rank(&a.title))
            .then_with(|| b.time.cmp(&a.time))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.key.cmp(&b.key))
    });
    // The same link on several feeds is one choice, offered once.
    let mut seen_links: HashSet<String> = HashSet::new();
    releases.retain(|r| seen_links.insert(r.link.clone()));
    rejected_ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
    let mut rejected: Vec<(String, String)> = Vec::new();
    for (_, title, reason) in rejected_ranked {
        if !rejected.contains(&(title.clone(), reason.clone())) {
            rejected.push((title, reason));
        }
    }
    EpMatch { releases, rejected }
}

/// Missing episodes of one followed show: numbers inside the known range
/// per numbering group that are neither downloaded, marked already-out,
/// nor covered by a season pack. Held episodes are listed as waiting.
pub fn compute_missing(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    records: &[EpisodeRecord],
) -> MissingResult {
    compute_missing_with_jobs(series, feeds, caches, records, &[])
}

/// Explicit-request overlay for one episode key: queued?, failed reason?
fn request_overlay(series: &Series, key: &str) -> (bool, Option<String>) {
    let mut queued = false;
    let mut failed: Option<String> = None;
    for r in &series.explicit_requests {
        if r.episode_key == key {
            match &r.state {
                ExplicitState::Queued => queued = true,
                ExplicitState::Failed(reason) => {
                    if failed.is_none() {
                        failed = Some(reason.clone());
                    }
                }
            }
        }
    }
    (queued, if queued { None } else { failed })
}

/// One row for a whole season pack that failed (job in Error, never
/// completed) or was removed unfinished, with the pack's cached releases
/// among its choices.
fn pack_row(
    series: &Series,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    cands: &[Cand],
    by_pack: &HashMap<u32, Vec<usize>>,
    season: u32,
) -> Option<MissingEpisode> {
    let pk = pack_key(season);
    let failed = match episode_coverage(series, records, jobs, &pk) {
        EpisodeCoverage::Failed { job_id, reason } => Some((job_id, reason)),
        EpisodeCoverage::Removed => None,
        _ => return None,
    };
    let pair = (Some(season), crate::rss::SEASON_ONLY);
    let indices = by_pack.get(&season).cloned().unwrap_or_default();
    let m = match_for(series, cands, &indices, pair, true, records, jobs);
    let prefix = format!("S{season:02}E");
    let earlier_completed = |job_id: &str| {
        records.iter().any(|r| {
            r.series_id == series.id
                && r.job_id != job_id
                && r.completed_at.is_some()
                && r.episode_keys
                    .iter()
                    .any(|k| k == &pk || k.starts_with(&prefix))
        })
    };
    let dismissed = failed.is_none() && series.skipped_episodes.contains(&pk);
    let (status, explanation) = match &failed {
        None if dismissed => (
            MissingStatus::Skipped,
            "You dismissed this season pack.".to_owned(),
        ),
        None => (
            MissingStatus::Removed,
            "Removed before it finished.".to_owned(),
        ),
        Some((job_id, reason)) if earlier_completed(job_id) => (
            MissingStatus::FailedUpgrade,
            format!("Upgrade failed: {reason}. Your earlier download is still recorded."),
        ),
        Some((_, reason)) => (MissingStatus::Failed, format!("Download failed: {reason}")),
    };
    let (queued_request, failed_request) = request_overlay(series, &pk);
    Some(MissingEpisode {
        season: Some(season),
        episode: crate::rss::SEASON_ONLY,
        key: pk.clone(),
        label: pk,
        status,
        skip_reason: dismissed.then_some(SkipReason::UserSkipped),
        releases: m.releases,
        explanation,
        queued_request,
        failed_request,
        failed_job: failed.map(|(job_id, _)| job_id),
        failed_title: series
            .episodes
            .get(&pack_key(season))
            .map(|st| st.title.clone())
            .unwrap_or_default(),
    })
}

/// [`compute_missing`] plus the engine job snapshot. A recorded
/// episode whose job is in Error (and has no completion) is listed as
/// failed — nothing is ever deleted for a failure; the row clears by
/// itself when the job later succeeds.
pub fn compute_missing_with_jobs(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
) -> MissingResult {
    let failed_ids: HashSet<String> = jobs
        .iter()
        .filter(|j| j.error.is_some())
        .map(|j| j.id.clone())
        .collect();
    let known = collect_known(series, feeds, caches, records, &failed_ids);
    // Packs are seasonal evidence too: a pack named by any title or record
    // next to absolute-only episodes is mixed numbering.
    let has_seasoned = known.all.iter().any(|(s, _)| s.is_some())
        || !known.downloaded_packs.is_empty()
        || !known.held_packs.is_empty()
        || !known.already_packs.is_empty()
        || !known.seen_packs.is_empty()
        || !known.failed_pack_jobs.is_empty();
    let has_absolute = known.all.iter().any(|(s, _)| s.is_none());
    if has_seasoned && has_absolute {
        return MissingResult::Unsure(
            "This show mixes season and absolute episode numbering, so missing episodes cannot be determined reliably."
                .to_owned(),
        );
    }
    // Pack coverage follows the same rule, from entries and records alike.
    let packs_cover = |season: Option<u32>| match season {
        Some(s) => matches!(
            episode_coverage(series, records, jobs, &pack_key(s)),
            EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress | EpisodeCoverage::Held
        ),
        None => false,
    };
    let mut groups: BTreeMap<Option<u32>, BTreeSet<u32>> = BTreeMap::new();
    for &(season, ep) in &known.all {
        // Pack-covered seasons are removed before the gap check so their
        // span cannot hide (or falsely create) another season's gap.
        if packs_cover(season) {
            continue;
        }
        groups.entry(season).or_default().insert(ep);
    }
    // An over-200 gap makes only its own season unsure; other seasons
    // still list their gaps.
    let mut notes: Vec<String> = Vec::new();
    let mut unsure_seasons: HashSet<Option<u32>> = HashSet::new();
    for (season, nums) in &groups {
        let mut prev: Option<u32> = None;
        for &n in nums {
            if let Some(p) = prev {
                if n.saturating_sub(p).saturating_sub(1) > 200 {
                    let what = match season {
                        Some(s) => format!(
                            "Season {s} cannot be listed reliably: its known episodes have a gap of more than 200 episodes."
                        ),
                        None => "Absolute numbering cannot be listed reliably: its known episodes have a gap of more than 200 episodes.".to_owned(),
                    };
                    notes.push(what);
                    unsure_seasons.insert(*season);
                    break;
                }
            }
            prev = Some(n);
        }
    }
    let cands = build_candidates(series, feeds, caches);
    // Index candidates by episode (and by pack season) once per load.
    let mut by_pair: HashMap<(Option<u32>, u32), Vec<usize>> = HashMap::new();
    let mut by_pack: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, c) in cands.iter().enumerate() {
        for p in &c.mapped {
            by_pair.entry(*p).or_default().push(i);
        }
        for s in &c.pack_seasons {
            by_pack.entry(*s).or_default().push(i);
        }
    }

    let mut out: Vec<MissingEpisode> = Vec::new();
    let mut pack_candidates: BTreeSet<u32> = known.failed_pack_jobs.keys().copied().collect();
    for r in records.iter().filter(|r| r.series_id == series.id) {
        for k in &r.episode_keys {
            if let Some(s) = parse_pack_key(k) {
                pack_candidates.insert(s);
            }
        }
    }
    let mut pack_failed_seasons: Vec<u32> = Vec::new();
    let mut pack_removed_seasons: Vec<u32> = Vec::new();
    for s in pack_candidates {
        match episode_coverage(series, records, jobs, &pack_key(s)) {
            EpisodeCoverage::Failed { .. } => pack_failed_seasons.push(s),
            EpisodeCoverage::Removed => pack_removed_seasons.push(s),
            _ => {}
        }
    }
    for (season, nums) in &groups {
        if unsure_seasons.contains(season) {
            continue;
        }
        if let Some(s) = season {
            if pack_failed_seasons.contains(s) {
                if let Some(row) = pack_row(series, records, jobs, &cands, &by_pack, *s) {
                    out.push(row);
                }
                continue;
            }
        }
        let (Some(&lo), Some(&hi)) = (nums.iter().next(), nums.iter().next_back()) else {
            continue;
        };
        for ep in lo..=hi {
            let pair = (*season, ep);
            let key = episode_key(*season, ep);
            let cov = episode_coverage(series, records, jobs, &key);
            if matches!(
                cov,
                EpisodeCoverage::Downloaded | EpisodeCoverage::InProgress
            ) {
                continue;
            }
            let held_pair = matches!(cov, EpisodeCoverage::Held);
            let mut indices: Vec<usize> = by_pair.get(&pair).cloned().unwrap_or_default();
            if let Some(s) = pair.0 {
                if let Some(v) = by_pack.get(&s) {
                    for &i in v {
                        if !indices.contains(&i) {
                            indices.push(i);
                        }
                    }
                }
            }
            let judge_unseen = matches!(
                cov,
                EpisodeCoverage::Held | EpisodeCoverage::Failed { .. } | EpisodeCoverage::Removed
            );
            let mut m = match_for(series, &cands, &indices, pair, judge_unseen, records, jobs);
            // The saved held release is always listed, once: as a choice
            // when explicit evaluation accepts it under current settings,
            // otherwise with the rejection reason as its note.
            if held_pair {
                if let Some(st) = series.episodes.get(&key) {
                    if let (Some(title), Some(link)) = (&st.held_title, &st.held_link) {
                        if !m.releases.iter().any(|r| r.link == *link) {
                            let synthetic = ExplicitRequest {
                                episode_key: key.clone(),
                                feed_id: String::new(),
                                title: title.clone(),
                                link: link.clone(),
                                time: st.added_at,
                                attempts: 0,
                                failed_job_id: String::new(),
                                state: ExplicitState::Queued,
                                for_others: false,
                            };
                            let decision = crate::series_poll::plan_explicit_request(
                                series, &synthetic, 0, records, jobs,
                            );
                            let accepted =
                                matches!(decision.action, JobAction::Add | JobAction::Upgrade);
                            let note = if accepted {
                                String::new()
                            } else {
                                explain_reason(
                                    &decision.reason,
                                    &synthetic.title,
                                    None,
                                    Some(&series.title),
                                )
                            };
                            m.releases.push(MissingRelease {
                                feed_id: String::new(),
                                feed_url: String::new(),
                                title: title.clone(),
                                link: link.clone(),
                                key: link.clone(),
                                time: st.added_at,
                                note,
                                can_download: accepted,
                            });
                        }
                    }
                }
            }
            let mut failed_job: Option<String> = None;
            let mut failed_title = String::new();
            let user_skipped = series
                .skipped_episodes
                .contains(&key)
                .then_some(SkipReason::UserSkipped);
            let (status, skip_reason, explanation) =
                if let EpisodeCoverage::Failed { job_id, reason } = &cov {
                    failed_title = series
                        .episodes
                        .get(&key)
                        .map(|st| st.title.clone())
                        .unwrap_or_default();
                    let earlier_completed = records.iter().any(|r| {
                        r.series_id == series.id
                            && &r.job_id != job_id
                            && r.completed_at.is_some()
                            && r.episode_keys.iter().any(|k| k == &key)
                    });
                    failed_job = Some(job_id.clone());
                    if earlier_completed {
                        (
                            MissingStatus::FailedUpgrade,
                            user_skipped,
                            format!(
                            "Upgrade failed: {reason}. Your earlier download is still recorded."
                        ),
                        )
                    } else {
                        (
                            MissingStatus::Failed,
                            user_skipped,
                            format!("Download failed: {reason}"),
                        )
                    }
                } else if user_skipped.is_some() {
                    (
                        MissingStatus::Skipped,
                        user_skipped,
                        "You skipped this episode.".to_owned(),
                    )
                } else if cov == EpisodeCoverage::Removed {
                    (
                        MissingStatus::Removed,
                        None,
                        "Removed before it finished.".to_owned(),
                    )
                } else if held_pair {
                    (
                        MissingStatus::Waiting,
                        None,
                        "Waiting for a better release.".to_owned(),
                    )
                } else {
                    match series
                        .seasons
                        .allows(&[pair], &[])
                        .and_then(|()| follow_boundary_allows(series, &[pair]))
                    {
                    Err("season-not-followed" | "no-season-number") => (
                        MissingStatus::Skipped,
                        Some(SkipReason::SeasonNotFollowed),
                        "Not one of the seasons you follow.".to_owned(),
                    ),
                    Err("outside-follow-start") => (
                        MissingStatus::Skipped,
                        Some(SkipReason::BeforeFollowStart),
                        "Before where you started following this show.".to_owned(),
                    ),
                    Err(_) => (
                        MissingStatus::Skipped,
                        Some(SkipReason::MixedNumbering),
                        "This episode uses a different numbering scheme than your follow setting."
                            .to_owned(),
                    ),
                    Ok(()) if !m.releases.is_empty() => (
                        MissingStatus::Available,
                        None,
                        "Available to download.".to_owned(),
                    ),
                    Ok(()) if !m.rejected.is_empty() => (
                        MissingStatus::Rejected,
                        None,
                        format!(
                            "In your feeds but not eligible:\n{}",
                            m.rejected
                                .iter()
                                .map(|(t, r)| format!("{t}: {r}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                    ),
                    Ok(()) => (
                        MissingStatus::Unavailable,
                        None,
                        "Not in your cached feeds.".to_owned(),
                    ),
                }
                };
            let (queued_request, failed_request) = request_overlay(series, &key);
            if failed_title.is_empty() && failed_request.is_some() {
                failed_title = series
                    .explicit_requests
                    .iter()
                    .find(|r| r.episode_key == key)
                    .map(|r| r.title.clone())
                    .unwrap_or_default();
            }
            out.push(MissingEpisode {
                season: *season,
                episode: ep,
                key: key.clone(),
                label: key,
                status,
                skip_reason,
                releases: m.releases,
                explanation,
                queued_request,
                failed_request,
                failed_job,
                failed_title,
            });
        }
    }
    for &s in &pack_failed_seasons {
        if !groups.contains_key(&Some(s)) {
            if let Some(row) = pack_row(series, records, jobs, &cands, &by_pack, s) {
                out.push(row);
            }
        }
    }
    // A counted episode row already shows that the season is incomplete.
    let shown: HashSet<u32> = out
        .iter()
        .filter(|e| e.status.counts())
        .filter_map(|e| e.season)
        .collect();
    for s in pack_removed_seasons {
        if !shown.contains(&s) {
            out.extend(pack_row(series, records, jobs, &cands, &by_pack, s));
        }
    }
    for e in &mut out {
        let batch_queued = series.explicit_requests.iter().any(|r| {
            r.episode_key == e.key
                && r.state == ExplicitState::Queued
                && covers_more_than_one(&r.title)
        });
        if batch_queued && e.skip_reason == Some(SkipReason::UserSkipped) {
            e.explanation
                .push_str("\nThe queued batch still downloads.");
        }
    }
    MissingResult::Episodes(out, notes)
}

/// [`compute_missing`] with the history snapshot still in entry form: an
/// unreadable history file is reported as such instead of flagging every
/// episode.
pub fn compute_missing_from_history_entry(
    series: &Series,
    feeds: &[Feed],
    caches: &[(String, Vec<CachedEntry>)],
    entry: &EpisodeHistoryEntry,
) -> MissingResult {
    match entry {
        EpisodeHistoryEntry::Loaded(history) => {
            let records: Vec<EpisodeRecord> = history
                .for_series(&series.id)
                .into_iter()
                .cloned()
                .collect();
            compute_missing(series, feeds, caches, &records)
        }
        EpisodeHistoryEntry::Missing => compute_missing(series, feeds, caches, &[]),
        EpisodeHistoryEntry::Unreadable(e) => MissingResult::Unreadable(format!(
            "Download history could not be read ({e}); missing episodes are not shown."
        )),
    }
}

/// Mark or unmark one episode as skipped by the user (kept sorted, unique).
pub fn set_skipped(series: &mut Series, episode_key: &str, skipped: bool) {
    if skipped {
        if !series.skipped_episodes.iter().any(|k| k == episode_key) {
            series.skipped_episodes.push(episode_key.to_owned());
            series.skipped_episodes.sort();
            series.skipped_episodes.dedup();
        }
    } else {
        series.skipped_episodes.retain(|k| k != episode_key);
    }
}

fn covers_more_than_one(title: &str) -> bool {
    let parsed = release::parse(title);
    raw_episodes(&parsed).len() > 1 || !parsed.pack_seasons.is_empty()
}

fn covers_pair(title: &str, pair: (Option<u32>, u32)) -> bool {
    let parsed = release::parse(title);
    parsed.season_episodes.contains(&pair)
        || pair.0.is_some_and(|s| parsed.pack_seasons.contains(&s))
}

/// The episode, or whole season, a row key stands for.
fn pair_of_key(key: &str) -> Option<(Option<u32>, u32)> {
    parse_episode_key(key)
        .or_else(|| parse_pack_key(key).map(|s| (Some(s), crate::rss::SEASON_ONLY)))
}

/// A pack being fetched again needs its row back if it is removed again.
fn clear_pack_dismissal(series: &mut Series, title: &str, episode_key: &str) {
    if let Some((Some(season), _)) = pair_of_key(episode_key) {
        if release::parse(title).pack_seasons.contains(&season) {
            set_skipped(series, &pack_key(season), false);
        }
    }
}

type Pairs = Vec<(Option<u32>, u32)>;

/// Everything that counts as missing for a show right now; `None` when that
/// cannot be told.
fn counted_pairs(
    store: &Store,
    series: &Series,
    jobs: &[JobSnap],
) -> Result<Option<Pairs>, CmdError> {
    let feeds = store.load_feeds()?;
    let caches: Vec<(String, Vec<CachedEntry>)> = feeds
        .iter()
        .map(|f| {
            (
                f.id.clone(),
                store.load_entry_cache(&f.id).unwrap_or_default(),
            )
        })
        .collect();
    let records = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h.for_series(&series.id).into_iter().cloned().collect(),
        EpisodeHistoryEntry::Missing => Vec::new(),
        EpisodeHistoryEntry::Unreadable(_) => return Ok(None),
    };
    Ok(
        match compute_missing_with_jobs(series, &feeds, &caches, &records, jobs) {
            MissingResult::Episodes(list, _) => Some(
                list.iter()
                    .filter(|e| e.status.counts())
                    .map(|e| (e.season, e.episode))
                    .collect(),
            ),
            _ => None,
        },
    )
}

/// Before a poll processes the requests: drop a batch that was kept by a skip
/// for other episodes, if these came some other way since. Returns the shows
/// that changed.
pub fn drop_unneeded_batches(store: &Store, shows: &mut [Series], jobs: &[JobSnap]) -> Vec<usize> {
    let kept = |r: &ExplicitRequest| r.for_others && r.state == ExplicitState::Queued;
    let mut changed = Vec::new();
    for (i, s) in shows.iter_mut().enumerate() {
        if !s.explicit_requests.iter().any(kept) {
            continue;
        }
        let missing = match counted_pairs(store, s, jobs) {
            Ok(Some(missing)) => missing,
            Ok(None) => continue,
            Err(e) => {
                log::warn!(
                    "missing: cannot tell if a batch is still needed: {}",
                    e.message
                );
                continue;
            }
        };
        let before = s.explicit_requests.len();
        s.explicit_requests
            .retain(|r| !kept(r) || missing.iter().any(|p| covers_pair(&r.title, *p)));
        if s.explicit_requests.len() != before {
            changed.push(i);
        }
    }
    changed
}

fn not_found(what: &str) -> CmdError {
    CmdError::new("not-found", format!("{what} not found"))
}

/// Persist one episode's skip state. Survives restarts; later polls ignore
/// single releases for it until it is unskipped. A skip also cancels that
/// episode's queued release, unless it is a batch or pack that brings another
/// missing episode. A pack key dismisses that pack's row the same way.
pub fn set_episode_skipped(
    store: &Store,
    series_id: &str,
    episode_key: &str,
    skipped: bool,
    jobs: &[JobSnap],
) -> Result<(), CmdError> {
    let mut list = store.load_series()?;
    let Some(s) = list.iter_mut().find(|s| s.id == series_id) else {
        return Err(not_found("followed show"));
    };
    set_skipped(s, episode_key, skipped);
    if skipped {
        let pair = pair_of_key(episode_key);
        let skips = &s.skipped_episodes;
        // A batch kept by an earlier skip may have been waiting for this
        // episode only.
        let affected = |r: &ExplicitRequest| {
            r.state == ExplicitState::Queued
                && skips.contains(&r.episode_key)
                && (r.episode_key == episode_key || pair.is_some_and(|p| covers_pair(&r.title, p)))
        };
        if s.explicit_requests.iter().any(affected) {
            let missing = counted_pairs(store, s, jobs)?;
            let affected: Vec<bool> = s.explicit_requests.iter().map(affected).collect();
            let mut affected = affected.into_iter();
            s.explicit_requests.retain_mut(|r| {
                if affected.next() != Some(true) {
                    return true;
                }
                r.for_others = true;
                // Not known: `drop_unneeded_batches` looks again at the next poll.
                missing
                    .as_ref()
                    .is_none_or(|m| m.iter().any(|p| covers_pair(&r.title, *p)))
            });
        }
    } else {
        for r in &mut s.explicit_requests {
            r.for_others &= r.episode_key != episode_key;
        }
    }
    store.upsert_series(s)?;
    Ok(())
}

/// Queue one cached release for explicit download of one missing episode.
/// Stored on the show's own request list (survives restarts and re-follows),
/// so the next poll downloads it past the follow boundary, a user skip,
/// and the wait hold — for this release only. One queued request per
/// episode: queueing another release replaces the previous choice.
/// Returns false when the same release is already queued.
pub fn queue_explicit_download(
    store: &Store,
    series_id: &str,
    feed_id: &str,
    entry_key: &str,
    episode_key: &str,
    jobs: &[JobSnap],
) -> Result<bool, CmdError> {
    let mut list = store.load_series()?;
    let Some(series) = list.iter_mut().find(|s| s.id == series_id) else {
        return Err(not_found("followed show"));
    };
    // A held episode's saved link can be queued even when the release has
    // aged out of the cache (no feed/entry left to look up).
    if feed_id.is_empty() {
        let held = series
            .episodes
            .get(episode_key)
            .filter(|st| is_held(st) && st.held_link.as_deref() == Some(entry_key))
            .and_then(|st| match (&st.held_title, &st.held_link) {
                (Some(t), Some(l)) => Some((t.clone(), l.clone())),
                _ => None,
            });
        let Some((title, link)) = held else {
            return Err(not_found("held release"));
        };
        if series.explicit_requests.iter().any(|r| {
            r.episode_key == episode_key
                && r.link == link
                && r.state == ExplicitState::Queued
                && !r.for_others
        }) {
            return Ok(false);
        }
        series
            .explicit_requests
            .retain(|r| r.episode_key != episode_key);
        series.explicit_requests.push(ExplicitRequest {
            episode_key: episode_key.to_owned(),
            feed_id: String::new(),
            title,
            link,
            time: 0,
            attempts: 0,
            failed_job_id: String::new(),
            state: ExplicitState::Queued,
            for_others: false,
        });
        store.upsert_series(series)?;
        return Ok(true);
    }
    let feeds = store.load_feeds()?;
    let Some(feed) = feeds.iter().find(|f| f.id == feed_id) else {
        return Err(not_found("feed"));
    };
    if !feed_allowed(series, feed) {
        return Err(CmdError::new(
            "invalid",
            "this release is not on one of the show's feeds",
        ));
    }
    let entries = store.load_entry_cache(feed_id)?;
    let Some(entry) = entries.iter().find(|e| e.key == entry_key) else {
        return Err(not_found("cached release"));
    };
    if !title_matches_series(series, &entry.title) {
        return Err(CmdError::new(
            "invalid",
            "this release is not for this show",
        ));
    }
    let Some(pair) = pair_of_key(episode_key) else {
        return Err(CmdError::new("invalid", "unknown episode"));
    };
    // One coverage rule: only Downloaded/InProgress episodes refuse a
    // Download; failed, removed, held and unseen episodes may be chosen.
    let records: Vec<EpisodeRecord> = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h
            .records
            .iter()
            .filter(|r| r.series_id == series_id)
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    match episode_coverage(series, &records, jobs, episode_key) {
        EpisodeCoverage::Downloaded => {
            return Err(CmdError::new("invalid", "episode already downloaded"))
        }
        EpisodeCoverage::InProgress => {
            return Err(CmdError::new("invalid", "episode is already downloading"))
        }
        _ => {}
    }
    if !covers_pair(&entry.title, pair) {
        return Err(CmdError::new(
            "invalid",
            "this release does not contain the episode",
        ));
    }
    if series.explicit_requests.iter().any(|r| {
        r.episode_key == episode_key
            && r.feed_id == feed_id
            && r.link == entry.link
            && r.state == ExplicitState::Queued
            && !r.for_others
    }) {
        return Ok(false);
    }
    series
        .explicit_requests
        .retain(|r| r.episode_key != episode_key);
    series.explicit_requests.push(ExplicitRequest {
        episode_key: episode_key.to_owned(),
        feed_id: feed_id.to_owned(),
        title: entry.title.clone(),
        link: entry.link.clone(),
        time: entry.time,
        attempts: 0,
        failed_job_id: String::new(),
        state: ExplicitState::Queued,
        for_others: false,
    });
    clear_pack_dismissal(series, &entry.title, episode_key);
    store.upsert_series(series)?;
    Ok(true)
}

/// Whether an error from adding a release is worth no retry.
pub fn failure_is_permanent(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("invalid") || e.contains("not found")
}

/// Record one failed attempt: temporary errors stay queued for up to 3
/// polls in total; permanent ones stop at once. The stored failure reason
/// never promises a retry that will not happen. `failed_job` (the job an
/// accepted attempt left in Error) is kept so Try again resumes it.
pub fn note_request_failure(
    request: &mut ExplicitRequest,
    permanent: bool,
    reason: String,
    failed_job: Option<&str>,
) {
    if let Some(job) = failed_job {
        request.failed_job_id = job.to_owned();
    }
    request.attempts = request.attempts.saturating_add(1);
    if permanent || request.attempts >= 3 {
        let reason = reason
            .replace("; it will be retried", "")
            .replace(", it will be retried", "")
            .replace(" will be retried", "");
        request.state = ExplicitState::Failed(reason);
    }
}

/// Drop a successfully downloaded episode's request(s). Returns whether
/// anything was removed.
pub fn finish_explicit_success(series: &mut Series, episode_key: &str) -> bool {
    let before = series.explicit_requests.len();
    series
        .explicit_requests
        .retain(|r| r.episode_key != episode_key);
    series.explicit_requests.len() != before
}

/// Reset a failed request for `episode_key` back to queued (Try again).
/// Returns false when there is no failed request for it.
pub fn retry_explicit_request(
    store: &Store,
    series_id: &str,
    episode_key: &str,
) -> Result<bool, CmdError> {
    let mut list = store.load_series()?;
    let Some(s) = list.iter_mut().find(|s| s.id == series_id) else {
        return Err(not_found("followed show"));
    };
    let Some(r) = s
        .explicit_requests
        .iter_mut()
        .find(|r| r.episode_key == episode_key && matches!(r.state, ExplicitState::Failed(_)))
    else {
        return Ok(false);
    };
    r.state = ExplicitState::Queued;
    r.attempts = 0;
    let title = r.title.clone();
    clear_pack_dismissal(s, &title, episode_key);
    store.upsert_series(s)?;
    Ok(true)
}
