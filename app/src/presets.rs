//! Named filters for the torrent list and named layouts of its columns. Both
//! live in the view preferences, so backups carry them.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::commands::{self, StatusFilter};
use crate::engine::Job;
use crate::store::UiPrefs;
use crate::tags::Tags;

pub const MAX_NAME_LEN: usize = 32;

/// Every condition that is set must hold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedFilter {
    pub name: String,
    /// A status row key; empty or "all" matches every status.
    pub status: String,
    /// The torrent carries at least one of these; empty matches every torrent.
    pub tags: Vec<String>,
    /// Part of the shown or the full name.
    pub text: String,
    /// Smallest and largest size in MiB; 0 means no limit.
    pub min_mb: u64,
    pub max_mb: u64,
    /// Added at most this many days ago; 0 means any time.
    pub added_days: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnPreset {
    pub name: String,
    /// Keys of the optional columns that are shown.
    pub shown: Vec<String>,
    pub widths: BTreeMap<String, i32>,
    pub order: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetError {
    NoName,
    NameTooLong,
    NoCondition,
    SizeRange,
}

impl fmt::Display for PresetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoName => write!(f, "Give it a name"),
            Self::NameTooLong => write!(f, "The name is longer than {MAX_NAME_LEN} characters"),
            Self::NoCondition => write!(f, "Choose at least one condition"),
            Self::SizeRange => write!(f, "The smallest size is above the largest"),
        }
    }
}

impl std::error::Error for PresetError {}

fn clean_name(raw: &str) -> Result<String, PresetError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(PresetError::NoName);
    }
    if name.chars().count() > MAX_NAME_LEN {
        return Err(PresetError::NameTooLong);
    }
    Ok(name.to_owned())
}

/// How many of `jobs` each filter matches, reading each name once.
pub fn match_counts(filters: &[SavedFilter], jobs: &[Job], tags: &Tags, now: u64) -> Vec<usize> {
    let needles: Vec<String> = filters.iter().map(SavedFilter::needle).collect();
    let mut counts = vec![0; filters.len()];
    for job in jobs {
        let names = OnceCell::new();
        for ((filter, needle), count) in filters.iter().zip(&needles).zip(&mut counts) {
            *count += usize::from(filter.matches_prepared(job, tags, now, needle, &names));
        }
    }
    counts
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl SavedFilter {
    pub fn matches(&self, job: &Job, tags: &Tags, now: u64) -> bool {
        self.matches_prepared(job, tags, now, &self.needle(), &OnceCell::new())
    }

    fn needle(&self) -> String {
        self.text.trim().to_lowercase()
    }

    /// `names` is filled on first use and can be shared between filters.
    fn matches_prepared(
        &self,
        job: &Job,
        tags: &Tags,
        now: u64,
        needle: &str,
        names: &OnceCell<(String, String)>,
    ) -> bool {
        const MIB: u64 = 1 << 20;
        let status = StatusFilter::from_key(&self.status);
        if status != StatusFilter::All && StatusFilter::of(job) != status {
            return false;
        }
        if !self.tags.is_empty() && !self.tags.iter().any(|t| tags.is_assigned(&job.id, t)) {
            return false;
        }
        if !needle.is_empty() {
            let (name, shown) = names.get_or_init(|| {
                let shown = crate::release::display_name(&job.name);
                (job.name.to_lowercase(), shown.to_lowercase())
            });
            if !name.contains(needle) && !shown.contains(needle) {
                return false;
            }
        }
        // A size that is not known yet cannot satisfy a size condition.
        if (self.min_mb > 0 || self.max_mb > 0) && job.size_bytes == 0 {
            return false;
        }
        if job.size_bytes < self.min_mb.saturating_mul(MIB) {
            return false;
        }
        if self.max_mb > 0 && job.size_bytes > self.max_mb.saturating_mul(MIB) {
            return false;
        }
        if self.added_days > 0 {
            let oldest = now.saturating_sub(u64::from(self.added_days) * 86_400);
            if job.added_at == 0 || job.added_at < oldest {
                return false;
            }
        }
        true
    }

    fn has_condition(&self) -> bool {
        StatusFilter::from_key(&self.status) != StatusFilter::All
            || !self.tags.is_empty()
            || !self.text.trim().is_empty()
            || self.min_mb > 0
            || self.max_mb > 0
            || self.added_days > 0
    }
}

/// The saved filter that is switched on, if it still exists.
pub fn active_filter(prefs: &UiPrefs) -> Option<&SavedFilter> {
    prefs
        .saved_filters
        .iter()
        .find(|f| f.name == prefs.active_filter)
}

/// Save a filter, replacing the one called `replaces` or one of the same name,
/// and switch it on.
pub fn save_filter(
    prefs: &mut UiPrefs,
    mut filter: SavedFilter,
    replaces: &str,
) -> Result<(), PresetError> {
    filter.name = clean_name(&filter.name)?;
    if !filter.has_condition() {
        return Err(PresetError::NoCondition);
    }
    if filter.max_mb > 0 && filter.min_mb > filter.max_mb {
        return Err(PresetError::SizeRange);
    }
    let at = prefs
        .saved_filters
        .iter()
        .position(|f| !replaces.is_empty() && f.name == replaces);
    prefs
        .saved_filters
        .retain(|f| !same_name(&f.name, &filter.name) && f.name != replaces);
    let at = at
        .unwrap_or(prefs.saved_filters.len())
        .min(prefs.saved_filters.len());
    apply_filter_name(prefs, &filter.name);
    prefs.saved_filters.insert(at, filter);
    Ok(())
}

/// Switch a saved filter on. The status row goes back to All, so that only the
/// filter's own conditions narrow the list.
pub fn apply_filter_name(prefs: &mut UiPrefs, name: &str) {
    prefs.active_filter = name.to_owned();
    prefs.status_filter = StatusFilter::All.as_key().to_owned();
}

pub fn delete_filter(prefs: &mut UiPrefs, name: &str) {
    prefs.saved_filters.retain(|f| f.name != name);
    if prefs.active_filter == name {
        prefs.active_filter.clear();
    }
}

/// Keep the current columns under a name, replacing a layout of the same name.
pub fn save_columns(prefs: &mut UiPrefs, name: &str) -> Result<(), PresetError> {
    let name = clean_name(name)?;
    let shown = commands::visible_columns(prefs)
        .into_iter()
        .map(|(key, _, _)| key.to_owned())
        .filter(|key| key != "name")
        .collect();
    let preset = ColumnPreset {
        name,
        shown,
        widths: prefs.col_widths.clone(),
        order: prefs.col_order.clone(),
    };
    match prefs
        .column_presets
        .iter_mut()
        .find(|p| same_name(&p.name, &preset.name))
    {
        Some(old) => *old = preset,
        None => prefs.column_presets.push(preset),
    }
    Ok(())
}

/// Switch the table to a saved layout. Returns false for an unknown name.
pub fn apply_columns(prefs: &mut UiPrefs, name: &str) -> bool {
    let Some(preset) = prefs
        .column_presets
        .iter()
        .find(|p| p.name == name)
        .cloned()
    else {
        return false;
    };
    // Shown first, so the table never passes through having no column.
    for key in &preset.shown {
        commands::set_column_visible(prefs, key, true);
    }
    for key in commands::column_keys() {
        if !preset.shown.iter().any(|k| k == key) {
            commands::set_column_visible(prefs, key, false);
        }
    }
    prefs.col_widths = preset.widths;
    prefs.col_order = preset.order;
    true
}

pub fn delete_columns(prefs: &mut UiPrefs, name: &str) {
    prefs.column_presets.retain(|p| p.name != name);
}

/// The layout the table matches right now, or an empty string.
pub fn current_columns(prefs: &UiPrefs) -> String {
    let now = commands::visible_columns(prefs);
    prefs
        .column_presets
        .iter()
        .find(|p| {
            let mut other = prefs.clone();
            apply_columns(&mut other, &p.name) && commands::visible_columns(&other) == now
        })
        .map(|p| p.name.clone())
        .unwrap_or_default()
}
