//! Episode download history: one record per real download, kept after the
//! torrent leaves the queue. Records say what was downloaded and where it
//! was last known; whether the file is still there is checked separately.

use crate::following::ALREADY_OUT;
use crate::series::{CandidateMatch, JobAction, Series};
use crate::store::{EpisodeHistoryEntry, EpisodeHistoryWriteError, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Whether a completed download's files can still be found on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Found,
    PartiallyFound,
    NotFound,
    Unknown,
}

impl Presence {
    pub fn label(self) -> &'static str {
        match self {
            Presence::Found => "Found",
            Presence::PartiallyFound => "Partly found",
            Presence::NotFound => "Not found",
            Presence::Unknown => "Unknown",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Presence::Found => "found",
            Presence::PartiallyFound => "partial",
            Presence::NotFound => "not-found",
            Presence::Unknown => "unknown",
        }
    }
}

/// Pure presence check with an injected file probe, for tests. `Found`
/// needs evidence of a file belonging to this job: a known video file, or a
/// location that is itself a file. A folder alone proves nothing, because a
/// shared download root looks the same whether this job's file is in it.
pub fn presence_with(
    completed_at: Option<u64>,
    location: Option<&str>,
    video_files: Option<&[String]>,
    is_file: impl Fn(&str) -> bool,
) -> Presence {
    if completed_at.is_none() {
        return Presence::Unknown;
    }
    if let Some(files) = video_files {
        if !files.is_empty() {
            let found = files.iter().filter(|f| is_file(f)).count();
            return match found {
                0 => Presence::NotFound,
                n if n == files.len() => Presence::Found,
                _ => Presence::PartiallyFound,
            };
        }
    }
    match location {
        Some(loc) if !loc.is_empty() && is_file(loc) => Presence::Found,
        _ => Presence::Unknown,
    }
}

/// One recorded download (one job for one show). A batch or pack covers
/// several episode keys in a single record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeRecord {
    #[serde(default)]
    pub series_id: String,
    #[serde(default)]
    pub series_title: String,
    #[serde(default)]
    pub episode_keys: Vec<String>,
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub release_title: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub quality_rank: u8,
    #[serde(default)]
    pub video_codec: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(default)]
    pub completed_at: Option<u64>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub video_files: Option<Vec<String>>,
    /// Where the tidy library put the episodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_files: Vec<String>,
    #[serde(default)]
    pub upgraded: bool,
    /// The user removed this torrent before it finished downloading.
    #[serde(default)]
    pub removed_incomplete: bool,
}

impl EpisodeRecord {
    pub(crate) fn same_download(&self, other: &Self) -> bool {
        self.series_id == other.series_id && self.job_id == other.job_id
    }

    /// Record for a matcher decision. Only real `Add`/`Upgrade` downloads
    /// with a real job id become records; holds and the already-out marker
    /// are not downloads.
    pub fn from_match(
        series: &Series,
        decision: &CandidateMatch,
        job_id: &str,
        title: &str,
        now: u64,
    ) -> Option<Self> {
        let upgraded = match decision.action {
            JobAction::Add => false,
            JobAction::Upgrade => true,
            JobAction::Hold | JobAction::Ignore => return None,
        };
        if job_id.is_empty() || job_id == ALREADY_OUT || decision.keys.is_empty() {
            return None;
        }
        let parsed = &decision.parsed;
        Some(Self {
            series_id: series.id.clone(),
            series_title: series.title.clone(),
            episode_keys: decision.keys.clone(),
            job_id: job_id.to_owned(),
            release_title: title.to_owned(),
            group: parsed.group.clone().unwrap_or_default(),
            resolution: parsed.resolution.clone().unwrap_or_default(),
            quality_rank: parsed.quality.map(|q| q.rank()).unwrap_or(255),
            video_codec: parsed.video_codec.clone().unwrap_or_default(),
            added_at: now,
            completed_at: None,
            location: None,
            video_files: None,
            library_files: Vec::new(),
            upgraded,
            removed_incomplete: false,
        })
    }

    /// Short quality text for the history dialog: the resolution when known,
    /// otherwise the coarse rank label.
    pub fn quality_text(&self) -> String {
        // Decide from the stored title, not the rank alone: old entries
        // store 0 for unknown quality, interim files may store 255, and a
        // parsed SD in the title is SD either way.
        let parsed = crate::release::parse(&self.release_title).quality;
        if parsed == Some(crate::release::Quality::Sd) {
            return "SD".to_owned();
        }
        if !self.resolution.is_empty() {
            return self.resolution.clone();
        }
        if let Some(q) = parsed {
            return q.as_str().to_owned();
        }
        match self.quality_rank {
            2 => "UHD".to_owned(),
            1 => "HD".to_owned(),
            _ => "Unknown".to_owned(),
        }
    }

    /// Whether this download's files can still be found. Checks the known
    /// video files themselves when they were recorded, not just the folder.
    pub fn presence(&self) -> Presence {
        presence_with(
            self.completed_at,
            self.location.as_deref(),
            self.video_files.as_deref(),
            |f| Path::new(f).is_file(),
        )
    }
}

/// All recorded downloads across shows, newest additions appended last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeHistory {
    #[serde(default)]
    pub records: Vec<EpisodeRecord>,
}

impl EpisodeHistory {
    /// Record a download for this show and job; a torrent removed unfinished
    /// and added again loses that mark.
    pub fn record_download(&mut self, record: EpisodeRecord) -> bool {
        if record.job_id.is_empty() || record.job_id == ALREADY_OUT {
            return false;
        }
        let mut changed = false;
        for row in self.records.iter_mut().filter(|r| r.same_download(&record)) {
            changed |= std::mem::take(&mut row.removed_incomplete);
        }
        self.add_episodes(record) | changed
    }

    /// Add the episodes this show and job have no record of yet. They join the
    /// unfinished record: on a completed one they would count as downloaded.
    fn add_episodes(&mut self, mut record: EpisodeRecord) -> bool {
        let known: Vec<&EpisodeRecord> = self
            .records
            .iter()
            .filter(|r| r.same_download(&record))
            .collect();
        if !known.is_empty() {
            let new = |k: &String| !known.iter().any(|r| r.episode_keys.contains(k));
            let keys: Vec<String> = record
                .episode_keys
                .iter()
                .filter(|k| new(k))
                .cloned()
                .collect();
            if keys.is_empty() {
                return false;
            }
            record.episode_keys = keys;
        }
        match self
            .records
            .iter_mut()
            .find(|r| r.same_download(&record) && r.completed_at.is_none())
        {
            Some(open) => open.episode_keys.append(&mut record.episode_keys),
            None => self.records.push(record),
        }
        true
    }

    /// Seed records from tracked episodes for downloads made before history
    /// existed: episodes sharing one real job id form one record. Skips held
    /// episodes (no job yet) and the already-out marker.
    pub fn seed_from_series(&mut self, series_list: &[Series]) -> bool {
        let mut changed = false;
        for series in series_list {
            let mut by_job: BTreeMap<String, Vec<(&String, &crate::series::EpisodeState)>> =
                BTreeMap::new();
            for (key, ep) in &series.episodes {
                if ep.job_id.is_empty() || ep.job_id == ALREADY_OUT {
                    continue;
                }
                by_job.entry(ep.job_id.clone()).or_default().push((key, ep));
            }
            for (job_id, eps) in by_job {
                let first = eps[0].1;
                let record = EpisodeRecord {
                    series_id: series.id.clone(),
                    series_title: series.title.clone(),
                    episode_keys: eps.iter().map(|(k, _)| (*k).clone()).collect(),
                    job_id,
                    release_title: first.title.clone(),
                    group: first.group.clone(),
                    resolution: first.resolution.clone(),
                    quality_rank: first.quality_rank,
                    video_codec: first.video_codec.clone(),
                    added_at: eps.iter().map(|(_, e)| e.added_at).min().unwrap_or(0),
                    completed_at: None,
                    location: None,
                    video_files: None,
                    library_files: Vec::new(),
                    upgraded: eps.iter().any(|(_, e)| e.upgraded),
                    removed_incomplete: false,
                };
                changed |= self.add_episodes(record);
            }
        }
        changed
    }

    /// Seed history from `series_list` only when no history file exists.
    /// Returns whether anything was seeded (and saved) plus any recovery
    /// warning from the load. An unreadable file is an error and is left
    /// untouched.
    pub fn seed_if_missing(
        store: &Store,
        series_list: &[Series],
    ) -> Result<(bool, Option<String>), StoreError> {
        let load = store.episode_history_load();
        match load.entry {
            EpisodeHistoryEntry::Loaded(_) => Ok((false, load.recovery_warning)),
            EpisodeHistoryEntry::Unreadable(e) => Err(e),
            EpisodeHistoryEntry::Missing => {
                let seeded = series_list.to_vec();
                let changed =
                    store.transact_episode_history(|history| history.seed_from_series(&seeded))?;
                Ok((changed, None))
            }
        }
    }

    /// Records for one show, newest first.
    pub fn for_series(&self, series_id: &str) -> Vec<&EpisodeRecord> {
        let mut mine: Vec<&EpisodeRecord> = self
            .records
            .iter()
            .filter(|r| r.series_id == series_id)
            .collect();
        mine.sort_by(|a, b| b.added_at.cmp(&a.added_at).then(a.job_id.cmp(&b.job_id)));
        mine
    }

    /// Whether any recorded download for the show covers this episode key.
    pub fn covers(&self, series_id: &str, key: &str) -> bool {
        self.records
            .iter()
            .any(|r| r.series_id == series_id && r.episode_keys.iter().any(|k| k == key))
    }

    /// Mark one show's records for a job removed-before-finished (never
    /// for records that already completed). Returns whether anything
    /// changed.
    pub fn mark_removed_incomplete(&mut self, series_id: &str, job_id: &str) -> bool {
        let mut changed = false;
        for record in self
            .records
            .iter_mut()
            .filter(|r| r.series_id == series_id && r.job_id == job_id)
        {
            if record.completed_at.is_none() && !record.removed_incomplete {
                record.removed_incomplete = true;
                changed = true;
            }
        }
        changed
    }

    /// Note a download's completion time and final location. The first
    /// completion time wins. Returns whether anything changed.
    pub fn mark_completed(
        &mut self,
        job_id: &str,
        completed_at: Option<u64>,
        location: Option<&str>,
        video_files: Option<&[String]>,
    ) -> bool {
        let mut changed = false;
        for record in self.records.iter_mut().filter(|r| r.job_id == job_id) {
            if record.completed_at.is_none() {
                if let Some(at) = completed_at {
                    record.completed_at = Some(at);
                    changed = true;
                }
            }
            if record.completed_at.is_some() && record.removed_incomplete {
                record.removed_incomplete = false;
                changed = true;
            }
            changed |= set_location_fields(record, location, video_files);
        }
        changed
    }

    /// Update a download's last known location without touching its
    /// completion time. A finished record stays where it is while a newer
    /// attempt at the same torrent runs in another folder. Returns whether
    /// anything changed.
    pub fn update_location(
        &mut self,
        job_id: &str,
        location: Option<&str>,
        video_files: Option<&[String]>,
    ) -> bool {
        let mut changed = false;
        let attempts: Vec<(String, Option<String>)> = self
            .records
            .iter()
            .filter(|r| r.job_id == job_id && r.completed_at.is_none())
            .map(|r| (r.series_id.clone(), r.location.clone()))
            .collect();
        for record in self.records.iter_mut().filter(|r| r.job_id == job_id) {
            let elsewhere = record.completed_at.is_some()
                && attempts
                    .iter()
                    .any(|(id, at)| *id == record.series_id && *at != record.location);
            if !elsewhere {
                changed |= set_location_fields(record, location, video_files);
            }
        }
        changed
    }

    /// The one serialized load-apply-save path for history changes, via
    /// `Store::transact_episode_history`. Callers must not do slow I/O
    /// (relocation, torrent fetches) inside `apply`.
    pub fn transact_history(
        store: &Store,
        apply: impl FnOnce(&mut Self) -> bool,
    ) -> Result<bool, EpisodeHistoryWriteError> {
        store.transact_episode_history(apply)
    }

    /// Apply a completion update as one transaction. Returns whether the
    /// stored history changed.
    pub fn note_completion(
        store: &Store,
        job_id: &str,
        completed_at: Option<u64>,
        location: Option<&str>,
        video_files: Option<&[String]>,
    ) -> Result<bool, StoreError> {
        Ok(Self::transact_history(store, |history| {
            history.mark_completed(job_id, completed_at, location, video_files)
        })?)
    }

    /// Apply a location update as one transaction.
    pub fn note_location(
        store: &Store,
        job_id: &str,
        location: Option<&str>,
        video_files: Option<&[String]>,
    ) -> Result<bool, StoreError> {
        Ok(Self::transact_history(store, |history| {
            history.update_location(job_id, location, video_files)
        })?)
    }
}

/// One job's location/completion update, collected during the poll and
/// applied onto the latest stored history at the final write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryNote {
    pub job_id: String,
    pub location: String,
    /// Absolute video file paths.
    pub files: Vec<String>,
    pub completed_at: Option<u64>,
}

impl HistoryNote {
    pub fn apply(&self, history: &mut EpisodeHistory) -> bool {
        let files_ref = if self.files.is_empty() {
            None
        } else {
            Some(self.files.as_slice())
        };
        match self.completed_at {
            Some(at) => {
                history.mark_completed(&self.job_id, Some(at), Some(&self.location), files_ref)
            }
            None => history.update_location(&self.job_id, Some(&self.location), files_ref),
        }
    }
}

fn set_location_fields(
    record: &mut EpisodeRecord,
    location: Option<&str>,
    video_files: Option<&[String]>,
) -> bool {
    let mut changed = false;
    if let Some(loc) = location {
        if !loc.is_empty() && record.location.as_deref() != Some(loc) {
            record.location = Some(loc.to_owned());
            changed = true;
        }
    }
    if let Some(files) = video_files {
        let files: Vec<String> = files.to_vec();
        if record.video_files.as_ref() != Some(&files) {
            record.video_files = Some(files);
            changed = true;
        }
    }
    changed
}

/// Video extensions counted as episode files. `.ts` is MPEG transport stream
/// here; torrent payloads rarely carry TypeScript.
pub fn is_video_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mkv" | "mp4" | "avi" | "webm" | "mov" | "m4v" | "ts" | "m2ts"
    )
}

/// Join a content folder with the job's relative file list, keeping only
/// video files, as absolute paths for the record.
pub fn video_file_paths(content_dir: &Path, rel_files: &[String]) -> Vec<String> {
    rel_files
        .iter()
        .map(|f| content_dir.join(f))
        .filter(|p| is_video_file(p))
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}
