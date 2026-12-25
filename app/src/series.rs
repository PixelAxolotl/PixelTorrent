use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// What to do with season/batch packs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchPolicy {
    Skip,
    /// Accept packs and single episodes. Default: avoids starving season
    /// packs when `last_episode` is still unknown.
    #[default]
    Prefer,
    Only,
}

impl BatchPolicy {
    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "skip" => Some(BatchPolicy::Skip),
            "prefer" => Some(BatchPolicy::Prefer),
            "only" => Some(BatchPolicy::Only),
            _ => None,
        }
    }
}

fn default_monitored() -> bool {
    true
}

/// Where a newly followed show starts taking releases from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowStart {
    /// Download every cached release of the show.
    #[default]
    AllCached,
    /// Only episodes newer than the highest one known when followed.
    FutureOnly,
    /// Episodes at or after the chosen starting episode.
    FromEpisode,
}

impl FollowStart {
    pub fn as_str(self) -> &'static str {
        match self {
            FollowStart::AllCached => "all",
            FollowStart::FutureOnly => "future",
            FollowStart::FromEpisode => "from",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "all" | "all-cached" => Some(FollowStart::AllCached),
            "future" | "future-only" => Some(FollowStart::FutureOnly),
            "from" | "from-episode" => Some(FollowStart::FromEpisode),
            _ => None,
        }
    }
}

/// One cached release approved by Follow preview and waiting for intake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRelease {
    pub feed_id: String,
    pub title: String,
    pub link: String,
    pub key: String,
    #[serde(default)]
    pub time: u64,
}

/// One release the user explicitly chose for a missing episode. Kept apart
/// from `follow_queue` so re-following a show cannot drop it; the poll
/// processes these through the same intake as everything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitRequest {
    pub episode_key: String,
    pub feed_id: String,
    pub link: String,
    pub title: String,
    #[serde(default)]
    pub time: u64,
    #[serde(default)]
    pub attempts: u8,
    /// Job left in Error by the last attempt, so Try again resumes that
    /// same torrent instead of adding the link again. Empty when none.
    #[serde(default)]
    pub failed_job_id: String,
    #[serde(default)]
    pub state: ExplicitState,
    /// Its episode was skipped since: the batch is wanted only for as long as
    /// it brings another missing one.
    #[serde(default)]
    pub for_others: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExplicitState {
    #[default]
    Queued,
    /// Download failed for good (until the user retries): plain reason.
    Failed(String),
}

/// Seasons a followed show is limited to. An empty list means every season.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonFilter {
    #[serde(default)]
    pub only: Vec<u32>,
    /// Whether a release whose name carries no season number is still taken.
    #[serde(default)]
    pub unnumbered: bool,
}

impl SeasonFilter {
    /// Check every episode and season pack of a release. A release reaching
    /// into any other season is skipped as a whole.
    pub fn allows(
        &self,
        episodes: &[(Option<u32>, u32)],
        pack_seasons: &[u32],
    ) -> Result<(), &'static str> {
        if self.only.is_empty() {
            return Ok(());
        }
        let outside = |s: &u32| !self.only.contains(s);
        if episodes.iter().filter_map(|e| e.0.as_ref()).any(outside)
            || pack_seasons.iter().any(outside)
        {
            return Err("season-not-followed");
        }
        if !self.unnumbered && episodes.iter().any(|e| e.0.is_none()) {
            return Err("no-season-number");
        }
        Ok(())
    }
}

/// Parse a season list such as "1, 3-4" or "S2". Empty text is every season.
pub fn parse_seasons(text: &str) -> Option<Vec<u32>> {
    let number = |t: &str| {
        let t = t.trim();
        let t = t.strip_prefix(['s', 'S']).unwrap_or(t);
        t.parse::<u32>().ok().filter(|n| (1..=999).contains(n))
    };
    let mut out = Vec::new();
    for part in text.split([',', ' ']).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (number(a)?, number(b)?);
                if a > b {
                    return None;
                }
                out.extend(a..=b);
            }
            None => out.push(number(part)?),
        }
    }
    out.sort_unstable();
    out.dedup();
    Some(out)
}

/// Structured acceptance rule for one series. All fields `serde(default)` so
/// old files without them still load.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityProfile {
    #[serde(default)]
    pub min_quality: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub video_codec: String,
    /// Soft codec preference: other codecs are still downloaded when the
    /// preferred one is not available. `video_codec` stays the strict filter.
    #[serde(default)]
    pub preferred_codec: String,
    /// Strict audio-channel filter ("2.0", "5.1", "6.1", "7.1"): when set,
    /// only releases whose parsed audio channels match download.
    #[serde(default)]
    pub preferred_channels: String,
    #[serde(default)]
    pub audio_codec: String,
    #[serde(default)]
    pub version: String,
    /// Exact group required (case-insensitive, preserves Feed.group semantics).
    #[serde(default)]
    pub required_group: String,
    #[serde(default)]
    pub preferred_groups: Vec<String>,
    #[serde(default)]
    pub avoided_groups: Vec<String>,
    #[serde(default)]
    pub wait_hours: u64,
    /// `preferred_groups` is a ranking, first is best. Off (old files), every
    /// listed group counts the same.
    #[serde(default)]
    pub ranked_groups: bool,
    #[serde(default)]
    pub batch: BatchPolicy,
    /// Highest resolution accepted, e.g. "1080p". Empty means no ceiling.
    #[serde(default)]
    pub max_resolution: String,
}

/// One tracked episode (or provisional hold waiting for a better group).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeState {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub quality_rank: u8,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub group: String,
    /// Video codec of the stored release, for codec-preference upgrades.
    #[serde(default)]
    pub video_codec: String,
    /// Audio channels of the stored release ("5.1"), persisted for file
    /// compatibility; no longer used by preference logic.
    #[serde(default)]
    pub audio_channels: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(default)]
    pub upgraded: bool,
    #[serde(default)]
    pub pending_upgrade_until: Option<u64>,
    /// The user picked this release by hand: automatic upgrades must
    /// leave this episode alone.
    #[serde(default)]
    pub explicit_choice: bool,
    #[serde(default)]
    pub held_title: Option<String>,
    #[serde(default)]
    pub held_link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Series {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub feed_urls: Vec<String>,
    #[serde(default)]
    pub profile: QualityProfile,
    /// Linked reusable quality preset (PT-07). When set, `profile` mirrors the
    /// preset's values; a direct quality edit clears this instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub folder: String,
    #[serde(default = "default_monitored")]
    pub monitored: bool,
    #[serde(default)]
    pub last_episode: Option<(Option<u32>, u32)>,
    #[serde(default)]
    pub episodes: BTreeMap<String, EpisodeState>,
    /// Match the parsed show name exactly instead of as a substring.
    #[serde(default)]
    pub exact: bool,
    /// Set when the show was just followed: the next poll downloads the
    /// cached releases (the episode it was followed on and earlier ones).
    #[serde(default)]
    pub backfill: bool,
    /// Follow boundary remembered across restarts.
    #[serde(default)]
    pub follow_start: FollowStart,
    /// First episode accepted for `FollowStart::FromEpisode` (season 0 means
    /// absolute numbering). `None` with `FromEpisode` accepts everything.
    #[serde(default)]
    pub follow_from: Option<(u32, u32)>,
    /// Highest known episode at follow time for `FollowStart::FutureOnly`.
    #[serde(default)]
    pub follow_after: Option<(u32, u32)>,
    /// Releases approved in the Follow preview, consumed by the poll worker.
    #[serde(default)]
    pub follow_queue: Vec<PendingRelease>,
    /// Episode keys (e.g. "S01E03") the user skipped in the Missing list.
    /// Blocks single-episode releases for later polls; batches/packs still
    /// download. Explicit downloads bypass it for one release only.
    #[serde(default)]
    pub skipped_episodes: Vec<String>,
    /// Releases chosen by hand from the Missing list, waiting for intake.
    #[serde(default)]
    pub explicit_requests: Vec<ExplicitRequest>,
    /// Seasons this follow is limited to.
    #[serde(default)]
    pub seasons: SeasonFilter,
    /// Speed group, seeding goals and priority for this show's new downloads.
    #[serde(default)]
    pub download: crate::show_download::ShowDownload,
    /// Set while older episodes are being paced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<crate::catch_up::CatchUp>,
    /// Episodes in files the user confirmed as already on disk.
    #[serde(default)]
    pub on_disk: BTreeSet<String>,
}

impl Series {
    pub fn new(id: &str, title: &str) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            aliases: Vec::new(),
            feed_urls: Vec::new(),
            profile: QualityProfile::default(),
            preset_id: None,
            folder: String::new(),
            monitored: true,
            last_episode: None,
            episodes: BTreeMap::new(),
            exact: false,
            backfill: false,
            follow_start: FollowStart::AllCached,
            follow_from: None,
            follow_after: None,
            follow_queue: Vec::new(),
            skipped_episodes: Vec::new(),
            explicit_requests: Vec::new(),
            seasons: SeasonFilter::default(),
            download: Default::default(),
            catch_up: None,
            on_disk: BTreeSet::new(),
        }
    }

    /// Whether a confirmed file holds this episode. A number without a season
    /// and the same number in season 1 are the same episode.
    pub fn on_disk_has(&self, season: Option<u32>, ep: u32) -> bool {
        let has = |season| self.on_disk.contains(&episode_key(season, ep));
        has(season) || (season == Some(1) && has(None)) || (season.is_none() && has(Some(1)))
    }

    /// Whether the app itself downloaded this episode, so that its upgrade
    /// rules apply whatever else is on disk.
    pub(crate) fn has_download(&self, key: &str) -> bool {
        self.episodes
            .get(key)
            .is_some_and(|st| !st.job_id.is_empty() && st.job_id != crate::following::ALREADY_OUT)
    }
}

fn episode_point(season: Option<u32>, ep: u32) -> (u32, u32) {
    (season.unwrap_or(0), ep)
}

/// Check every episode of a release against the show's follow boundary.
/// A batch crossing the cutoff is skipped as a whole. Mixing absolute and
/// seasonal numbering with the stored boundary is reported separately from
/// simply being before the cutoff.
pub fn follow_boundary_allows(
    series: &Series,
    episodes: &[(Option<u32>, u32)],
) -> Result<(), &'static str> {
    if episodes.is_empty() {
        return Ok(());
    }
    match series.follow_start {
        FollowStart::AllCached => Ok(()),
        FollowStart::FutureOnly => match series.follow_after {
            None => Ok(()),
            Some(bound) => follow_boundary_check(episodes, bound, false),
        },
        FollowStart::FromEpisode => match series.follow_from {
            None => Ok(()),
            Some(bound) => follow_boundary_check(episodes, bound, true),
        },
    }
}

fn follow_boundary_check(
    episodes: &[(Option<u32>, u32)],
    bound: (u32, u32),
    inclusive: bool,
) -> Result<(), &'static str> {
    // Bound season 0 is the sentinel for absolute numbering.
    let bound_absolute = bound.0 == 0;
    for &(season, ep) in episodes {
        let ep_absolute = ep != crate::rss::SEASON_ONLY && season.is_none();
        if ep_absolute != bound_absolute {
            return Err("mixed-numbering");
        }
    }
    for &(season, ep) in episodes {
        if ep == crate::rss::SEASON_ONLY {
            let Some(season) = season else {
                return Err("mixed-numbering");
            };
            let inside = if inclusive {
                season > bound.0 || (season == bound.0 && bound.1 <= 1)
            } else {
                season > bound.0
            };
            if !inside {
                return Err("outside-follow-start");
            }
        } else {
            let point = episode_point(season, ep);
            let inside = if inclusive {
                point >= bound
            } else {
                point > bound
            };
            if !inside {
                return Err("outside-follow-start");
            }
        }
    }
    Ok(())
}

/// Stable key for (season, episode). `None` season = absolute numbering.
pub fn episode_key(season: Option<u32>, ep: u32) -> String {
    match season {
        Some(s) => format!("S{s:02}E{ep:02}"),
        None => format!("E{ep:02}"),
    }
}

/// Lowercase with apostrophes and colons dropped and spaces collapsed, so
/// "Journey\u{2019}s End" matches a release named "Journey's End" or
/// "Journeys End".
pub fn fold_title(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\'' | '`' | '\u{2018}' | '\u{2019}' | '\u{2bc}' | ':' | '\u{ff1a}'
            )
        })
        .collect();
    kept.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Case-insensitive title/alias substring match on the release title.
/// Empty aliases never match (avoids false positives on short aliases).
pub fn title_matches_series(series: &Series, title: &str) -> bool {
    if series.exact {
        let stem = fold_title(&crate::following::stem(title));
        let parsed = crate::release::parse(title).title.map(|t| fold_title(&t));
        return std::iter::once(&series.title)
            .chain(series.aliases.iter())
            .map(|a| fold_title(a.trim()))
            .filter(|a| !a.is_empty())
            .any(|a| parsed.as_deref() == Some(a.as_str()) || a == stem);
    }
    let lower = fold_title(title);
    let t = series.title.trim();
    if !t.is_empty() && lower.contains(&fold_title(t)) {
        return true;
    }
    series.aliases.iter().any(|a| {
        let a = a.trim();
        !a.is_empty() && lower.contains(&fold_title(a))
    })
}

/// What the matcher decided for one release title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobAction {
    Add,
    Hold,
    Upgrade,
    Ignore,
}

/// One evaluated candidate: every episode key the title covers plus why.
#[derive(Debug, Clone)]
pub struct CandidateMatch {
    pub keys: Vec<String>,
    pub episodes: Vec<(Option<u32>, u32)>,
    pub parsed: crate::release::ParsedRelease,
    pub action: JobAction,
    pub reason: String,
}

pub fn resolution_rank(res: &str) -> u8 {
    match res {
        "2160p" => 4,
        "1440p" => 3,
        "1080p" => 2,
        "720p" => 1,
        _ => 0,
    }
}

/// True when a release is not above the ceiling `max`: an exact resolution
/// ("1080p") or a quality label ("SD", "HD", "UHD", "4K"). Empty means no
/// ceiling.
pub fn within_max_resolution(max: &str, parsed: &crate::release::ParsedRelease) -> bool {
    use crate::release::Quality;
    let max = max.trim();
    if max.is_empty() {
        return true;
    }
    let ceiling_quality = match max.to_uppercase().as_str() {
        "SD" => Some(Quality::Sd),
        "HD" => Some(Quality::Hd),
        "UHD" | "4K" => Some(Quality::Uhd),
        _ => None,
    };
    if let Some(ceiling) = ceiling_quality {
        return parsed.quality.is_none_or(|q| q.rank() <= ceiling.rank());
    }
    let ceiling = resolution_rank(max);
    ceiling == 0 || resolution_rank(parsed.resolution.as_deref().unwrap_or("")) <= ceiling
}

fn quality_rank_of(parsed: &crate::release::ParsedRelease) -> u8 {
    parsed.quality.map(|q| q.rank()).unwrap_or(0)
}

fn group_in(list: &[String], group: Option<&str>) -> bool {
    let Some(g) = group else { return false };
    list.iter().any(|p| p.eq_ignore_ascii_case(g))
}

/// Place in the ranking, 0 is best. An unlisted group comes after every listed
/// one. Without ranking all listed groups share place 0.
pub fn group_place(p: &QualityProfile, group: Option<&str>) -> usize {
    let found = group.and_then(|g| {
        p.preferred_groups
            .iter()
            .position(|w| w.eq_ignore_ascii_case(g))
    });
    match found {
        Some(i) if p.ranked_groups => i,
        Some(_) => 0,
        None => p.preferred_groups.len().max(1),
    }
}

/// Ordering bonus for later ranking: quality wins, then resolution, then a
/// preferred-group edge (+1). Used with `BatchPolicy::Prefer`.
pub fn candidate_score(parsed: &crate::release::ParsedRelease, profile: &QualityProfile) -> u32 {
    let q = u32::from(quality_rank_of(parsed));
    let r = u32::from(resolution_rank(parsed.resolution.as_deref().unwrap_or("")));
    let pref = u32::from(group_in(&profile.preferred_groups, parsed.group.as_deref()));
    q * 10 + r * 2 + pref
}

/// True when a wait window is on and the release is not what the show prefers
/// (a preferred group or the preferred video codec), so a better one may
/// still come.
fn wants_wait(series: &Series, parsed: &crate::release::ParsedRelease) -> bool {
    let p = &series.profile;
    // An episode already out when catch-up started has had its wait.
    let older = series
        .catch_up
        .as_ref()
        .is_some_and(|c| c.is_older(&parsed.season_episodes));
    !older
        && p.wait_hours > 0
        && ((!p.preferred_groups.is_empty() && group_place(p, parsed.group.as_deref()) > 0)
            || !same_opt(parsed.video_codec.as_deref(), &p.preferred_codec))
}

/// True when the candidate has a preferred video codec that the stored
/// release lacks.
fn codec_beats(
    p: &QualityProfile,
    parsed: &crate::release::ParsedRelease,
    st: &EpisodeState,
) -> bool {
    let codec = p.preferred_codec.trim();
    !codec.is_empty()
        && same_opt(parsed.video_codec.as_deref(), codec)
        && !st.video_codec.eq_ignore_ascii_case(codec)
}

fn same_opt(got: Option<&str>, want: &str) -> bool {
    let want = want.trim();
    want.is_empty() || got.is_some_and(|g| g.eq_ignore_ascii_case(want))
}

pub fn profile_allows(
    profile: &QualityProfile,
    parsed: &crate::release::ParsedRelease,
) -> Option<String> {
    if let Some(min) = crate::release::Quality::from_label(&profile.min_quality) {
        match parsed.quality {
            Some(q) if q.rank() >= min.rank() => {}
            _ => return Some("below-min-quality".to_owned()),
        }
    }
    if !same_opt(parsed.source.as_deref(), &profile.source) {
        return Some("source-mismatch".to_owned());
    }
    if !same_opt(parsed.video_codec.as_deref(), &profile.video_codec) {
        return Some("video-codec-mismatch".to_owned());
    }
    if !same_opt(parsed.audio_codec.as_deref(), &profile.audio_codec) {
        return Some("audio-codec-mismatch".to_owned());
    }
    if !same_opt(
        parsed.audio_channels.as_deref(),
        &profile.preferred_channels,
    ) {
        return Some("audio-channels-mismatch".to_owned());
    }
    if !same_opt(parsed.version.as_deref(), &profile.version) {
        return Some("version-mismatch".to_owned());
    }
    let req = profile.required_group.trim();
    if !req.is_empty()
        && !parsed
            .group
            .as_deref()
            .is_some_and(|g| g.eq_ignore_ascii_case(req))
    {
        return Some("required-group-mismatch".to_owned());
    }
    if !within_max_resolution(&profile.max_resolution, parsed) {
        return Some("above-max-resolution".to_owned());
    }
    if group_in(&profile.avoided_groups, parsed.group.as_deref()) {
        return Some("avoided-group".to_owned());
    }
    match profile.batch {
        BatchPolicy::Skip if parsed.batch => return Some("batch-skipped".to_owned()),
        BatchPolicy::Only if !parsed.batch => return Some("single-skipped".to_owned()),
        _ => {}
    }
    None
}

/// Evaluate one release title against a series without touching state.
/// Absolute numbers (no season) inherit the season hint from
/// `series.last_episode` only for the direct next episode; otherwise they
/// stay season-less.
/// Batches split into unseen vs already-seen keys: unseen keys get Add/Hold
/// on their own, while seen keys are judged for upgrade against every stored
/// entry. Replacing a hold (`job_id` empty) is an Add and never consumes the
/// single upgrade. An expired hold (past `pending_upgrade_until`) promotes to
/// Add; the worker re-evaluates the stored `held_title` after the deadline so
/// the held link still downloads.
pub fn evaluate_candidate(series: &Series, title: &str, now: u64) -> CandidateMatch {
    evaluate_candidate_inner(series, title, now, None, false, false, &|_| false)
}

/// Like [`evaluate_candidate`], for one episode the user explicitly chose:
/// only the follow boundary, a user skip, and the wait hold are lifted for
/// that episode (a pack season covering it counts). Profile, duplicate,
/// pack-covered and upgrade rules still apply, so batches keep their
/// unseen-only split and never overwrite downloaded episodes.
/// `pack_removed`: the season's recorded pack was removed unfinished, so it
/// no longer covers any episode of that season. `covered`: the episode of that
/// key is here or on its way, so a batch does not take it over.
pub fn evaluate_candidate_explicit(
    series: &Series,
    title: &str,
    now: u64,
    explicit: (Option<u32>, u32),
    replaceable: bool,
    pack_removed: bool,
    covered: &dyn Fn(&str) -> bool,
) -> CandidateMatch {
    evaluate_candidate_inner(
        series,
        title,
        now,
        Some(explicit),
        replaceable,
        pack_removed,
        covered,
    )
}

fn evaluate_candidate_inner(
    series: &Series,
    title: &str,
    now: u64,
    explicit: Option<(Option<u32>, u32)>,
    replaceable: bool,
    pack_removed: bool,
    covered: &dyn Fn(&str) -> bool,
) -> CandidateMatch {
    let parsed = crate::release::parse(title);
    let mk = |action: JobAction,
              reason: &str,
              keys: Vec<String>,
              episodes: Vec<(Option<u32>, u32)>| CandidateMatch {
        keys,
        episodes,
        parsed: parsed.clone(),
        action,
        reason: reason.to_owned(),
    };
    if !title_matches_series(series, title) {
        return mk(JobAction::Ignore, "title-mismatch", Vec::new(), Vec::new());
    }
    if parsed.season_episodes.is_empty() {
        if parsed.pack_seasons.is_empty() {
            return mk(JobAction::Ignore, "no-episode", Vec::new(), Vec::new());
        }
        if let Some(reason) = profile_allows(&series.profile, &parsed) {
            return mk(JobAction::Ignore, &reason, Vec::new(), Vec::new());
        }
        let chosen =
            explicit.is_some_and(|(s, _)| s.is_some_and(|s| parsed.pack_seasons.contains(&s)));
        if let Err(reason) = series.seasons.allows(&[], &parsed.pack_seasons) {
            if !chosen {
                return mk(JobAction::Ignore, reason, Vec::new(), Vec::new());
            }
        }
        return evaluate_season_pack(series, &parsed, mk, explicit, replaceable);
    }
    if let Some(reason) = profile_allows(&series.profile, &parsed) {
        return mk(JobAction::Ignore, &reason, Vec::new(), Vec::new());
    }
    // Each episode keeps the season written next to it; absolute numbers
    // inherit the last-known season only for the direct next episode
    // ("Show - 13" after S02E12). Anything else stays season-less (E<n>)
    // instead of guessing.
    let last = series.last_episode;
    let mut episodes: Vec<(Option<u32>, u32)> = parsed
        .season_episodes
        .iter()
        .map(|&(season, e)| {
            if season.is_some() {
                (season, e)
            } else if explicit == Some((season, e)) {
                // The requested episode keeps the numbering it was saved
                // with; the season hint must not retarget it.
                (season, e)
            } else {
                let hint = match last {
                    Some((s, last_ep)) if e == last_ep + 1 => s,
                    _ => None,
                };
                (hint, e)
            }
        })
        .collect();
    episodes.sort();
    episodes.dedup();
    let keys: Vec<String> = episodes.iter().map(|&(s, e)| episode_key(s, e)).collect();
    // A user skip blocks this episode's single releases (batches and packs
    // still download); an explicit queue entry bypasses it in plan_for_item.
    if episodes.len() == 1
        && explicit != Some(episodes[0])
        && series.skipped_episodes.iter().any(|k| k == &keys[0])
    {
        return mk(JobAction::Ignore, "you-skipped", keys, episodes);
    }
    if let Err(reason) = follow_boundary_allows(series, &episodes) {
        if !explicit.is_some_and(|e| episodes.contains(&e)) {
            return mk(JobAction::Ignore, reason, keys, episodes);
        }
    }
    if let Err(reason) = series.seasons.allows(&episodes, &[]) {
        if !explicit.is_some_and(|e| episodes.contains(&e)) {
            return mk(JobAction::Ignore, reason, keys, episodes);
        }
    }
    // A season pack on record covers the rest of its season; drop those
    // covered keys individually before deciding what the release adds.
    let mut kept: Vec<(String, (Option<u32>, u32))> = Vec::new();
    let mut found_on_disk = false;
    for (k, e) in keys.iter().cloned().zip(episodes.iter().copied()) {
        // An absolute number may have been given a season above.
        let absolute = parsed.season_episodes.contains(&(None, e.1));
        if explicit != Some(e)
            && !series.has_download(&k)
            && (series.on_disk_has(e.0, e.1) || (absolute && series.on_disk_has(None, e.1)))
        {
            found_on_disk = true;
            continue;
        }
        let pack_failed_for_explicit = (replaceable && explicit == Some(e))
            || (pack_removed && explicit.is_some_and(|(season, _)| season == e.0));
        if !series.episodes.contains_key(&k)
            && pack_recorded(series, e.0)
            && !pack_failed_for_explicit
        {
            continue;
        }
        kept.push((k, e));
    }
    if let Some(chosen) = explicit.filter(|e| episodes.contains(e)) {
        kept.retain(|(k, e)| *e == chosen || !covered(k));
    }
    if kept.is_empty() {
        let reason = if found_on_disk {
            "on-disk"
        } else {
            "covered-by-pack"
        };
        return mk(JobAction::Ignore, reason, keys, episodes);
    }
    let (mut keys, mut episodes): (Vec<String>, Vec<(Option<u32>, u32)>) = kept.into_iter().unzip();

    if keys.iter().any(|k| series.episodes.contains_key(k)) {
        // Batch split: unseen keys are decided on their own so one seen
        // episode can't swallow new ones (or wrongly mark them upgraded).
        let pick = |want_unseen: bool| {
            keys.iter()
                .zip(episodes.iter())
                .filter(|(k, _)| series.episodes.contains_key(*k) != want_unseen)
                .map(|(k, e)| (k.clone(), *e))
                .collect::<Vec<_>>()
        };
        let mut unseen = pick(true);
        // An explicitly requested episode that is only held, or whose
        // recorded job failed, joins the batch's new episodes so the
        // choice is always recorded, and so do others like it.
        let mut joined_explicit = false;
        if let Some(e) = explicit.filter(|e| episodes.contains(e)) {
            let is_new = unseen.iter().any(|(_, ep)| *ep == e);
            if is_new || replaceable {
                joined_explicit = !is_new;
                unseen = keys.iter().cloned().zip(episodes.iter().copied()).collect();
            }
        }
        if !unseen.is_empty() {
            let (ukeys, ueps): (Vec<String>, Vec<(Option<u32>, u32)>) = unseen.into_iter().unzip();
            // First pass: hold non-preferred groups when a preferred group
            // could still arrive inside the wait window.
            if wants_wait(series, &parsed) {
                if explicit.is_some_and(|e| ueps.contains(&e)) {
                    return mk(JobAction::Add, "explicit-download", ukeys, ueps);
                }
                return mk(JobAction::Hold, "wait-preferred", ukeys, ueps);
            }
            let reason = if joined_explicit {
                "explicit-download"
            } else if ukeys.len() == keys.len() {
                "new-episode"
            } else {
                "partial-batch"
            };
            return mk(JobAction::Add, reason, ukeys, ueps);
        }
    } else {
        // First pass: hold non-preferred groups when a preferred group could
        // still arrive inside the wait window.
        if wants_wait(series, &parsed) {
            if explicit.is_some_and(|e| episodes.contains(&e)) {
                return mk(JobAction::Add, "explicit-download", keys, episodes);
            }
            return mk(JobAction::Hold, "wait-preferred", keys, episodes);
        }
        return mk(JobAction::Add, "new-episode", keys, episodes);
    }
    // Every key seen: judge the upgrade against every stored entry.
    let mut seen: Vec<&EpisodeState> = keys.iter().filter_map(|k| series.episodes.get(k)).collect();
    // Automatic releases judge only unpinned episodes, so a batch covering a
    // pinned episode never changes its entry.
    if explicit.is_none() {
        let unpinned: Vec<(String, (Option<u32>, u32))> = keys
            .iter()
            .zip(episodes.iter())
            .filter(|(k, _)| !series.episodes.get(*k).is_some_and(|st| st.explicit_choice))
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        if unpinned.is_empty() {
            return mk(JobAction::Ignore, "explicit-choice", keys, episodes);
        }
        if unpinned.len() != keys.len() {
            let (k2, e2): (Vec<String>, Vec<(Option<u32>, u32)>) = unpinned.into_iter().unzip();
            seen = k2.iter().filter_map(|k| series.episodes.get(k)).collect();
            keys = k2;
            episodes = e2;
        }
    }
    if seen.iter().any(|st| st.upgraded) {
        return mk(JobAction::Ignore, "already-upgraded", keys, episodes);
    }
    let cand_q = quality_rank_of(&parsed);
    let cand_r = resolution_rank(parsed.resolution.as_deref().unwrap_or(""));
    let improves_vs = |st: &EpisodeState| {
        cand_q > st.quality_rank
            || (cand_q == st.quality_rank && cand_r > resolution_rank(&st.resolution))
    };
    let place = group_place(&series.profile, parsed.group.as_deref());
    let stored_place = |stored: &str| group_place(&series.profile, Some(stored));
    let outranks = |stored: &str| place < stored_place(stored);
    // With a ranking, the codec never lifts a worse group over a better one.
    let better_pick = |st: &EpisodeState| {
        outranks(&st.group)
            || (codec_beats(&series.profile, &parsed, st)
                && (!series.profile.ranked_groups || place <= stored_place(&st.group)))
    };
    // Holds were never downloaded: replacing them is an Add and never
    // consumes the single upgrade. While the wait runs, only a preferred or
    // better release replaces the hold; after the deadline any re-evaluated
    // release (including the stored held title) promotes it so the episode
    // still downloads.
    if seen.iter().all(|st| st.job_id.is_empty()) {
        // An explicit choice replaces the hold outright.
        if explicit.is_some_and(|e| episodes.contains(&e)) {
            return mk(JobAction::Add, "explicit-download", keys, episodes);
        }
        let expired = seen
            .iter()
            .all(|st| st.pending_upgrade_until.is_none_or(|u| now >= u));
        // With a ranking, the release already held downloads at the deadline
        // unless the newcomer is at least as good a group.
        if series.profile.ranked_groups
            && expired
            && seen
                .iter()
                .all(|st| place > group_place(&series.profile, Some(&st.group)) && !improves_vs(st))
        {
            return mk(JobAction::Ignore, "duplicate", keys, episodes);
        }
        let preferred_beats = seen.iter().any(|st| better_pick(st));
        // A better group that is still not the wanted one takes over the
        // hold and keeps waiting until the same deadline.
        if series.profile.ranked_groups
            && !expired
            && preferred_beats
            && wants_wait(series, &parsed)
            && !seen.iter().all(|st| improves_vs(st))
        {
            return mk(JobAction::Hold, "wait-preferred", keys, episodes);
        }
        if expired || preferred_beats || seen.iter().all(|st| improves_vs(st)) {
            let reason = if expired {
                "hold-expired"
            } else {
                "replace-hold"
            };
            return mk(JobAction::Add, reason, keys, episodes);
        }
        return mk(JobAction::Ignore, "duplicate", keys, episodes);
    }
    // Mixed held + downloaded keys are judged by the downloaded entries; an
    // Upgrade also replaces the remaining holds.
    let mut any_improves = false;
    let mut any_in_window = false;
    let mut all_upgrade = true;
    let window = series.profile.wait_hours.saturating_mul(3600);
    for st in seen.iter().filter(|st| !st.job_id.is_empty()) {
        let improves = improves_vs(st);
        any_improves |= improves;
        let in_window = series.profile.wait_hours > 0 && now < st.added_at.saturating_add(window);
        any_in_window |= in_window;
        let preferred_beats = better_pick(st);
        if !(improves || (in_window && preferred_beats)) {
            all_upgrade = false;
        }
    }
    if all_upgrade {
        return mk(JobAction::Upgrade, "better-release", keys, episodes);
    }
    if series.profile.wait_hours > 0 && !any_in_window && !any_improves {
        return mk(JobAction::Ignore, "wait-expired", keys, episodes);
    }
    mk(JobAction::Ignore, "duplicate", keys, episodes)
}

/// Key of a whole-season pack, apart from the `S02E05` episode keys.
pub fn pack_key(season: u32) -> String {
    format!("S{season:02}PACK")
}

fn pack_recorded(series: &Series, season: Option<u32>) -> bool {
    season.is_some_and(|s| series.episodes.contains_key(&pack_key(s)))
}

/// True when an episode of `season` was really downloaded (not held, and
/// not just listed in the feed when the show was followed).
fn season_downloaded(series: &Series, season: u32) -> bool {
    let prefix = format!("S{season:02}E");
    series
        .episodes
        .keys()
        .any(|k| k.starts_with(&prefix) && series.has_download(k))
        || series
            .on_disk
            .iter()
            .any(|k| k.starts_with(&prefix) || (season == 1 && k.starts_with('E')))
}

/// A release naming whole seasons without episodes. `BatchPolicy` already
/// let it through `profile_allows`: it downloads once per season, and only
/// while that season has neither a pack nor downloaded episodes, so a pack
/// never duplicates data and later single episodes of its season are skipped.
fn evaluate_season_pack(
    series: &Series,
    parsed: &crate::release::ParsedRelease,
    mk: impl Fn(JobAction, &str, Vec<String>, Vec<(Option<u32>, u32)>) -> CandidateMatch,
    explicit: Option<(Option<u32>, u32)>,
    replaceable: bool,
) -> CandidateMatch {
    let episodes: Vec<(Option<u32>, u32)> = parsed
        .pack_seasons
        .iter()
        .map(|&s| (Some(s), crate::rss::SEASON_ONLY))
        .collect();
    let keys: Vec<String> = parsed.pack_seasons.iter().map(|&s| pack_key(s)).collect();
    // A pack chosen for one missing episode lifts the boundary and the
    // season-covered check for that season only, and records only that
    // season's pack; a duplicate pack still stops.
    let chosen_season = explicit
        .and_then(|(s, _)| s)
        .filter(|s| parsed.pack_seasons.contains(s));
    let chosen = chosen_season.is_some();
    let (episodes, keys) = match chosen_season {
        Some(cs) => (
            episodes
                .into_iter()
                .filter(|(s, _)| *s == Some(cs))
                .collect::<Vec<_>>(),
            vec![pack_key(cs)],
        ),
        None => (episodes, keys),
    };
    if let Err(reason) = follow_boundary_allows(series, &episodes) {
        if !chosen {
            return mk(JobAction::Ignore, reason, keys, episodes);
        }
    }
    if !replaceable && keys.iter().any(|k| series.episodes.contains_key(k)) {
        return mk(JobAction::Ignore, "duplicate", keys, episodes);
    }
    if !chosen
        && parsed
            .pack_seasons
            .iter()
            .any(|&s| season_downloaded(series, s))
    {
        return mk(JobAction::Ignore, "season-covered", keys, episodes);
    }
    mk(JobAction::Add, "season-pack", keys, episodes)
}

/// Persist a decision into `series.episodes`. `Add` inserts one state per key,
/// `Hold` inserts a provisional entry carrying the held title/link, `Upgrade`
/// replaces and caps at one upgrade (`upgraded = true`).
pub fn record_episode(
    series: &mut Series,
    decision: &CandidateMatch,
    job_id: &str,
    title: &str,
    link: &str,
    now: u64,
) {
    let parsed = &decision.parsed;
    match decision.action {
        JobAction::Ignore => {}
        JobAction::Add => {
            for ((season, ep), key) in decision.episodes.iter().zip(decision.keys.iter()) {
                series.episodes.insert(
                    key.clone(),
                    EpisodeState {
                        job_id: job_id.to_owned(),
                        title: title.to_owned(),
                        link: link.to_owned(),
                        quality_rank: quality_rank_of(parsed),
                        resolution: parsed.resolution.clone().unwrap_or_default(),
                        group: parsed.group.clone().unwrap_or_default(),
                        video_codec: parsed.video_codec.clone().unwrap_or_default(),
                        audio_channels: parsed.audio_channels.clone().unwrap_or_default(),
                        added_at: now,
                        upgraded: false,
                        pending_upgrade_until: None,
                        explicit_choice: false,
                        held_title: None,
                        held_link: None,
                    },
                );
                bump_last(series, *season, *ep);
            }
        }
        JobAction::Hold => {
            let fresh = now.saturating_add(series.profile.wait_hours.saturating_mul(3600));
            // Replacing a held release does not restart the wait.
            let until = decision
                .keys
                .iter()
                .filter_map(|k| series.episodes.get(k))
                .filter(|st| st.job_id.is_empty())
                .filter_map(|st| st.pending_upgrade_until)
                .min()
                .unwrap_or(fresh);
            for ((season, ep), key) in decision.episodes.iter().zip(decision.keys.iter()) {
                series.episodes.insert(
                    key.clone(),
                    EpisodeState {
                        job_id: String::new(),
                        title: title.to_owned(),
                        link: link.to_owned(),
                        quality_rank: quality_rank_of(parsed),
                        resolution: parsed.resolution.clone().unwrap_or_default(),
                        group: parsed.group.clone().unwrap_or_default(),
                        video_codec: parsed.video_codec.clone().unwrap_or_default(),
                        audio_channels: parsed.audio_channels.clone().unwrap_or_default(),
                        added_at: now,
                        upgraded: false,
                        pending_upgrade_until: Some(until),
                        explicit_choice: false,
                        held_title: Some(title.to_owned()),
                        held_link: Some(link.to_owned()),
                    },
                );
                bump_last(series, *season, *ep);
            }
        }
        JobAction::Upgrade => {
            for ((season, ep), key) in decision.episodes.iter().zip(decision.keys.iter()) {
                series.episodes.insert(
                    key.clone(),
                    EpisodeState {
                        job_id: job_id.to_owned(),
                        title: title.to_owned(),
                        link: link.to_owned(),
                        quality_rank: quality_rank_of(parsed),
                        resolution: parsed.resolution.clone().unwrap_or_default(),
                        group: parsed.group.clone().unwrap_or_default(),
                        video_codec: parsed.video_codec.clone().unwrap_or_default(),
                        audio_channels: parsed.audio_channels.clone().unwrap_or_default(),
                        added_at: now,
                        upgraded: true,
                        pending_upgrade_until: None,
                        explicit_choice: false,
                        held_title: None,
                        held_link: None,
                    },
                );
                bump_last(series, *season, *ep);
            }
        }
    }
}

fn bump_last(series: &mut Series, season: Option<u32>, ep: u32) {
    if ep == crate::rss::SEASON_ONLY {
        return;
    }
    let rank = (season.unwrap_or(0), ep);
    let cur = series.last_episode.map(|(s, e)| (s.unwrap_or(0), e));
    if cur.is_none_or(|c| rank > c) {
        series.last_episode = Some((season, ep));
    }
}
