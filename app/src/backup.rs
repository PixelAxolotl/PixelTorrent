//! Backup and restore of everything the user set up: settings, feeds,
//! download rules, followed shows, release picks and tags.
//!
//! The backup is one readable JSON file. Restoring parses and checks the
//! whole file before touching any store file, so a bad or newer-format
//! file changes nothing. Each store file keeps its own `.bak` of what it
//! replaced. Torrents in progress and their resume data are not part of a
//! backup: they belong to the downloads folder, not to the configuration.
//!
//! The file contains feed addresses (some carry personal keys) and any
//! proxy address from the settings, so it should be kept private.

use crate::following::Picks;
use crate::history::EpisodeHistory;
use crate::rules::DownloadRule;
use crate::series::Series;
use crate::store::{Feed, Settings, Store, StoreError};
use crate::tags::Tags;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Marker written to every backup file.
pub const APP_NAME: &str = "PixelTorrent";
/// Format version this build writes and the newest it can read.
pub const FORMAT: u32 = 1;

#[derive(Debug)]
pub enum BackupError {
    Store(StoreError),
    Json(serde_json::Error),
    /// Not a PixelTorrent backup file.
    NotABackup,
    /// Written by a newer PixelTorrent.
    TooNew(u32),
    /// A restore step failed and the previous episode history could not be
    /// put back; carries the full explanation.
    HistoryRollback(String),
    /// The backup itself is not usable (e.g. duplicate preset ids/names).
    Invalid(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Store(e) => write!(f, "{e}"),
            BackupError::Json(e) => write!(f, "backup file is damaged: {e}"),
            BackupError::NotABackup => write!(f, "this is not a PixelTorrent backup file"),
            BackupError::TooNew(v) => write!(
                f,
                "this backup was made by a newer PixelTorrent (format {v}); update the app first"
            ),
            BackupError::HistoryRollback(msg) | BackupError::Invalid(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<StoreError> for BackupError {
    fn from(e: StoreError) -> Self {
        BackupError::Store(e)
    }
}

impl From<crate::store::EpisodeHistoryWriteError> for BackupError {
    fn from(e: crate::store::EpisodeHistoryWriteError) -> Self {
        BackupError::Store(e.into())
    }
}

impl From<serde_json::Error> for BackupError {
    fn from(e: serde_json::Error) -> Self {
        BackupError::Json(e)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub app: String,
    pub format: u32,
    pub created_at: u64,
    pub settings: Settings,
    #[serde(default)]
    pub feeds: Vec<Feed>,
    #[serde(default)]
    pub rules: Vec<DownloadRule>,
    #[serde(default)]
    pub series: Vec<Series>,
    #[serde(default)]
    pub picks: Picks,
    #[serde(default)]
    pub tags: Tags,
    /// `None` in backups made before episode history existed.
    #[serde(default)]
    pub episode_history: Option<EpisodeHistory>,
    /// `None` in backups made before quality presets existed (PT-07): keep
    /// the current presets instead of replacing them with an empty list.
    #[serde(default)]
    pub quality_presets: Option<Vec<crate::quality_presets::QualityPreset>>,
    /// `None` in backups made before the airing calendar: keep the current
    /// calendar shows instead of clearing them.
    #[serde(default)]
    pub calendar_watch: Option<crate::store::CalendarWatch>,
}

/// What a restore changed, for the confirmation message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSummary {
    pub feeds: usize,
    pub rules: usize,
    pub series: usize,
    /// True when the backup carried history and it replaced the current one.
    pub history_replaced: bool,
    /// True when the current history file was unreadable. A backup with
    /// history replaced it after a copy was kept; without history it was
    /// left alone.
    pub history_unreadable: bool,
    pub quality_presets: usize,
    /// True when the backup carried presets and they replaced the current ones.
    pub presets_replaced: bool,
    /// True when the current preset file was unreadable. A backup with
    /// presets replaced it after a copy was kept; without presets it was
    /// left alone.
    pub presets_unreadable: bool,
    /// Copy kept of the previous history file during this restore.
    pub history_preserved: Option<std::path::PathBuf>,
    /// Copy kept of the previous preset file during this restore.
    pub presets_preserved: Option<std::path::PathBuf>,
}

impl fmt::Display for RestoreSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut history_clause = if self.history_replaced {
            "Episode download history replaced from the backup.".to_owned()
        } else if self.history_unreadable {
            "Current episode download history is unreadable and was left unchanged.".to_owned()
        } else {
            "Current episode download history kept (seeded where missing).".to_owned()
        };
        if let Some(p) = &self.history_preserved {
            history_clause.push_str(&format!(
                " A copy of the previous history is at {}.",
                p.display()
            ));
        }
        let mut presets_clause = if self.presets_replaced {
            format!("{} quality preset(s) restored.", self.quality_presets)
        } else if self.presets_unreadable {
            "Current quality presets are unreadable and were left unchanged.".to_owned()
        } else {
            "Current quality presets kept.".to_owned()
        };
        if let Some(p) = &self.presets_preserved {
            presets_clause.push_str(&format!(
                " A copy of the previous preset file is at {}.",
                p.display()
            ));
        }
        write!(
            f,
            "Restored settings, {} feed(s), {} rule(s) and {} followed show(s). {} {} Restart PixelTorrent to apply everything.",
            self.feeds, self.rules, self.series, history_clause, presets_clause
        )
    }
}

/// Collect the current configuration from `store`.
pub fn create(store: &Store, now: u64) -> Result<Backup, BackupError> {
    let series = store.load_series()?;
    // No history file yet: seed in memory from the tracked episodes so the
    // backup still carries what history would have known (without writing).
    let episode_history = match store.episode_history_entry() {
        crate::store::EpisodeHistoryEntry::Loaded(history) => Some(history),
        crate::store::EpisodeHistoryEntry::Missing => {
            let mut history = EpisodeHistory::default();
            history.seed_from_series(&series);
            Some(history)
        }
        crate::store::EpisodeHistoryEntry::Unreadable(e) => return Err(e.into()),
    };
    Ok(Backup {
        app: APP_NAME.to_owned(),
        format: FORMAT,
        created_at: now,
        settings: store.load_settings()?,
        feeds: store.load_feeds()?,
        rules: store.load_rules()?,
        picks: store.load_picks()?,
        tags: store.load_tags()?,
        series,
        episode_history,
        quality_presets: Some(store.load_quality_presets()?),
        calendar_watch: Some(store.load_calendar_watch()?),
    })
}

pub fn to_json(backup: &Backup) -> Result<String, BackupError> {
    Ok(serde_json::to_string_pretty(backup)?)
}

/// Parse and validate a backup file's text.
pub fn parse(json: &str) -> Result<Backup, BackupError> {
    // Check the header first so unrelated JSON reports "not a backup"
    // rather than a confusing field error.
    let header: serde_json::Value = serde_json::from_str(json)?;
    if header.get("app").and_then(|v| v.as_str()) != Some(APP_NAME) {
        return Err(BackupError::NotABackup);
    }
    let format = header
        .get("format")
        .and_then(|v| v.as_u64())
        .ok_or(BackupError::NotABackup)? as u32;
    if format > FORMAT {
        return Err(BackupError::TooNew(format));
    }
    Ok(serde_json::from_value(header)?)
}

/// What restoring `backup` will do to episode history, for the
/// confirmation dialog shown before anything is replaced.
pub fn restore_history_notice(
    backup: &Backup,
    current: &crate::store::EpisodeHistoryEntry,
) -> String {
    let unreadable = matches!(current, crate::store::EpisodeHistoryEntry::Unreadable(_));
    match (&backup.episode_history, unreadable) {
        (Some(_), true) => {
            "Your current episode download history is unreadable; a copy of it will be kept and the backup's history will replace it.".to_owned()
        }
        (Some(_), false) => {
            "The episode download history in this backup will replace your current episode download history.".to_owned()
        }
        (None, true) => {
            "This backup has no episode download history, and your current history is unreadable, so it will be left unchanged.".to_owned()
        }
        (None, false) => {
            "This backup has no episode download history, so your current history will be kept (seeded where missing).".to_owned()
        }
    }
}

/// Refuse a backup whose presets cannot be told apart: duplicate ids,
/// duplicate names (Unicode case-insensitive), or a blank name. Checked
/// before anything is written.
fn validate_preset_list(
    presets: &[crate::quality_presets::QualityPreset],
) -> Result<(), BackupError> {
    use std::collections::HashSet;
    let mut ids: HashSet<&str> = HashSet::new();
    let mut names: HashSet<String> = HashSet::new();
    for p in presets {
        if p.name.trim().is_empty() {
            return Err(BackupError::Invalid(
                "This backup has a quality preset with an empty name.".to_owned(),
            ));
        }
        if !ids.insert(p.id.as_str()) {
            return Err(BackupError::Invalid(format!(
                "This backup has two quality presets with the same id ({})",
                p.id
            )));
        }
        if !names.insert(p.name.trim().to_lowercase()) {
            return Err(BackupError::Invalid(format!(
                "This backup has two quality presets called \"{}\"",
                p.name.trim()
            )));
        }
    }
    Ok(())
}

/// What restoring `backup` will do to quality presets, for the confirmation
/// dialog shown before anything is replaced.
pub fn restore_presets_notice(
    backup: &Backup,
    current: &crate::store::QualityPresetsEntry,
) -> String {
    let unreadable = matches!(current, crate::store::QualityPresetsEntry::Unreadable(_));
    match (&backup.quality_presets, unreadable) {
        (Some(_), true) => {
            "Your current quality presets are unreadable; a copy of them will be kept and the backup's presets will replace them.".to_owned()
        }
        (Some(_), false) => {
            "The quality presets in this backup will replace your current quality presets.".to_owned()
        }
        (None, true) => {
            "This backup has no quality presets, and your current preset file is unreadable, so it will be left unchanged.".to_owned()
        }
        (None, false) => {
            "This backup has no quality presets, so your current presets will be kept.".to_owned()
        }
    }
}

/// Write a parsed backup into `store`, replacing settings, feeds, rules,
/// series, picks and tags. Order: validate, then history, presets, shows,
/// and the rest; a failure after the preset step puts the previous presets
/// back, and the locked history operation puts history back too.
pub fn restore(store: &Store, backup: &Backup) -> Result<RestoreSummary, BackupError> {
    use crate::store::{EpisodeHistoryRestoreError, QualityPresetsRestoreOutcome};
    if let Some(presets) = &backup.quality_presets {
        validate_preset_list(presets)?;
    }
    // One locked history operation (see Store::restore_episode_history_with):
    // a backup with history replaces it, after keeping a copy of any
    // unreadable original; an older backup only seeds what is missing, so
    // locations that cannot be rebuilt from episodes are not deleted.
    let mut presets_outcome: Option<QualityPresetsRestoreOutcome> = None;
    let outcome = store.restore_episode_history_with(
        backup.episode_history.as_ref(),
        &backup.series,
        |kept_copies| {
            // Presets before shows, so a restored show can never reconcile
            // against a stale local preset if the preset write fails.
            let p_out = match store
                .restore_quality_presets_step(backup.quality_presets.as_deref(), kept_copies)
            {
                Ok(p_out) => p_out,
                Err(e) => {
                    // The step records its kept copy before writing, so a
                    // failed preset write can still report where it is.
                    return Err(match (e, kept_copies.last()) {
                        (StoreError::Io(ioe), Some(p)) => {
                            BackupError::Store(StoreError::Io(std::io::Error::new(
                                ioe.kind(),
                                format!(
                                    "{ioe}; a copy of the damaged preset file is at {}",
                                    p.display()
                                ),
                            )))
                        }
                        (other, _) => BackupError::Store(other),
                    });
                }
            };
            // On any failure past here the locked operation rolls every
            // snapshotted file (presets included) back byte for byte.
            store.save_series(&backup.series)?;
            store.save_settings(&backup.settings)?;
            store.save_feeds(&backup.feeds)?;
            store.save_rules(&backup.rules)?;
            store.save_picks(&backup.picks)?;
            store.save_tags(&backup.tags)?;
            if let Some(watch) = &backup.calendar_watch {
                store.save_calendar_watch(watch)?;
            }
            presets_outcome = Some(p_out);
            Ok(())
        },
    );
    if outcome.is_ok() {
        // Episodes on disk are about this computer's files, not the backup's.
        if let Err(e) = crate::on_disk::reapply(store) {
            log::warn!("restore: episodes on disk not updated: {}", e.message);
        }
    }
    match outcome {
        Ok(outcome) => Ok(RestoreSummary {
            feeds: backup.feeds.len(),
            rules: backup.rules.len(),
            series: backup.series.len(),
            history_replaced: outcome.replaced,
            history_unreadable: outcome.unreadable,
            quality_presets: backup.quality_presets.as_ref().map_or(0, Vec::len),
            presets_replaced: presets_outcome.as_ref().is_some_and(|o| o.replaced),
            presets_unreadable: presets_outcome.as_ref().is_some_and(|o| o.unreadable),
            history_preserved: outcome.preserved.clone(),
            presets_preserved: presets_outcome.as_ref().and_then(|o| o.preserved.clone()),
        }),
        Err(EpisodeHistoryRestoreError::Step(e)) => Err(e),
        Err(e) => {
            let msg = e.to_string();
            match e {
                EpisodeHistoryRestoreError::History(he) => Err(he.into()),
                EpisodeHistoryRestoreError::Snapshot(se) => Err(BackupError::Store(se)),
                EpisodeHistoryRestoreError::Journal(_) => Err(BackupError::Invalid(msg)),
                _ => Err(BackupError::HistoryRollback(msg)),
            }
        }
    }
}
