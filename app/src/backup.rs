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
        }
    }
}

impl std::error::Error for BackupError {}

impl From<StoreError> for BackupError {
    fn from(e: StoreError) -> Self {
        BackupError::Store(e)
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
}

/// What a restore changed, for the confirmation message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSummary {
    pub feeds: usize,
    pub rules: usize,
    pub series: usize,
}

impl fmt::Display for RestoreSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Restored settings, {} feed(s), {} rule(s) and {} followed show(s). Restart PixelTorrent to apply everything.",
            self.feeds, self.rules, self.series
        )
    }
}

/// Collect the current configuration from `store`.
pub fn create(store: &Store, now: u64) -> Result<Backup, BackupError> {
    Ok(Backup {
        app: APP_NAME.to_owned(),
        format: FORMAT,
        created_at: now,
        settings: store.load_settings()?,
        feeds: store.load_feeds()?,
        rules: store.load_rules()?,
        series: store.load_series()?,
        picks: store.load_picks()?,
        tags: store.load_tags()?,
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

/// Write a parsed backup into `store`, replacing settings, feeds, rules,
/// series, picks and tags.
pub fn restore(store: &Store, backup: &Backup) -> Result<RestoreSummary, BackupError> {
    store.save_settings(&backup.settings)?;
    store.save_feeds(&backup.feeds)?;
    store.save_rules(&backup.rules)?;
    store.save_series(&backup.series)?;
    store.save_picks(&backup.picks)?;
    store.save_tags(&backup.tags)?;
    Ok(RestoreSummary {
        feeds: backup.feeds.len(),
        rules: backup.rules.len(),
        series: backup.series.len(),
    })
}
