//! Reusable quality profiles ("Quality presets", PT-07). A preset owns a
//! [`QualityProfile`]; assigning it copies the values into each show's profile
//! and links the show, so editing the preset later updates every linked show.
//! Matching never reads presets: it only ever sees `Series.profile`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::series::{QualityProfile, Series};
use crate::store::{series_id_for, Store, StoreError};

/// One named, reusable set of quality values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityPreset {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub profile: QualityProfile,
}

#[derive(Debug)]
pub enum PresetError {
    Store(StoreError),
    EmptyName,
    DuplicateName(String),
    NotFound(String),
    SeriesNotFound(String),
    /// The preset file is damaged (recovered from its backup copy, or
    /// unreadable): edits are blocked until the user repairs it.
    Damaged {
        recovered: bool,
    },
    /// The write after unlinking failed, and putting the show files back
    /// failed too; every file that could not be put back is named.
    PutBackFailed {
        step: String,
        failures: Vec<String>,
    },
}

impl fmt::Display for PresetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PresetError::Store(e) => write!(f, "{e}"),
            PresetError::EmptyName => write!(f, "A preset needs a name."),
            PresetError::DuplicateName(name) => {
                write!(f, "A preset called \"{name}\" already exists.")
            }
            PresetError::NotFound(id) => write!(f, "Quality preset {id} no longer exists."),
            PresetError::SeriesNotFound(id) => write!(f, "Show {id} no longer exists."),
            PresetError::PutBackFailed { step, failures } => {
                write!(
                    f,
                    "{step}; some show files could not be put back: {}. Check series.json and series.json.bak before continuing.",
                    failures.join("; ")
                )
            }
            PresetError::Damaged { recovered } => {
                if *recovered {
                    write!(
                        f,
                        "Quality presets need repair first: the preset file is damaged and the older backup copy is in use. Use \"Use the spare copy\" in the presets manager."
                    )
                } else {
                    write!(
                        f,
                        "Quality presets need repair first: the preset file is damaged and no readable copy exists. Use \"Start with no presets\" in the presets manager."
                    )
                }
            }
        }
    }
}

impl std::error::Error for PresetError {}

impl From<StoreError> for PresetError {
    fn from(e: StoreError) -> Self {
        PresetError::Store(e)
    }
}

fn lock(store: &Store) -> MutexGuard<'_, ()> {
    store
        .quality_lock()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Presets for an edit transaction: while the file is recovered-from-spare
/// or unreadable every edit refuses, so the older copy can never silently
/// become the main file over linked shows. Caller holds the quality lock.
fn load_presets_checked(store: &Store) -> Result<Vec<QualityPreset>, PresetError> {
    use crate::store::QualityPresetsEntry;
    match store.quality_presets_entry_locked() {
        QualityPresetsEntry::Loaded(v) => Ok(v),
        QualityPresetsEntry::Missing => Ok(Vec::new()),
        QualityPresetsEntry::Recovered(_) => Err(PresetError::Damaged { recovered: true }),
        QualityPresetsEntry::Unreadable(_) => Err(PresetError::Damaged { recovered: false }),
    }
}

/// What a repair did: the presets now in force, the shows unlinked (their
/// values unchanged), and where the damaged file was copied aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairOutcome {
    pub presets: Vec<QualityPreset>,
    pub unlinked_titles: Vec<String>,
    pub preserved: Option<std::path::PathBuf>,
}

/// Shows a repair would unlink: linked to a preset missing from the
/// recovered list, or holding values that differ from it.
fn repair_unlinks(series: &[Series], presets: &[QualityPreset]) -> (Vec<String>, Vec<String>) {
    let by_id: std::collections::BTreeMap<&str, &QualityProfile> = presets
        .iter()
        .map(|p| (p.id.as_str(), &p.profile))
        .collect();
    let mut ids = Vec::new();
    let mut titles = Vec::new();
    for s in series {
        if let Some(pid) = &s.preset_id {
            let keep = by_id.get(pid.as_str()).is_some_and(|p| s.profile == **p);
            if !keep {
                ids.push(s.id.clone());
                titles.push(s.title.clone());
            }
        }
    }
    titles.sort();
    (ids, titles)
}

/// A repair the user has been shown and is about to confirm: whether the
/// spare copy is in use, the presets it would write, and the shows it
/// would unlink. Confirming rechecks all of it under the write lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRepair {
    pub recovered: bool,
    pub presets: Vec<QualityPreset>,
    pub affected_ids: Vec<String>,
    pub affected_titles: Vec<String>,
}

impl PendingRepair {
    pub fn confirm_text(&self) -> String {
        let base = if self.recovered {
            "Use the spare copy?"
        } else {
            "Start with no presets?"
        };
        if self.affected_titles.is_empty() {
            format!("{base} Shows keep their current quality values.")
        } else {
            format!(
                "{base} These shows will become Custom and keep their current quality values: {}.",
                self.affected_titles.join(", ")
            )
        }
    }
}

/// Outcome of confirming a pending repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairConfirmResult {
    Applied(RepairOutcome),
    Changed(Box<PendingRepair>),
    /// The preset file is healthy (or absent) again: nothing was written.
    NotNeeded(Vec<QualityPreset>),
}

/// Current repair state: (recovered-from-spare, presets in force).
/// Caller holds the quality lock.
fn repair_state(store: &Store) -> (bool, Vec<QualityPreset>) {
    use crate::store::QualityPresetsEntry;
    match store.quality_presets_entry_locked() {
        QualityPresetsEntry::Recovered(v) => (true, v),
        QualityPresetsEntry::Unreadable(_) => (false, Vec::new()),
        QualityPresetsEntry::Loaded(v) => (false, v),
        QualityPresetsEntry::Missing => (false, Vec::new()),
    }
}

fn build_pending_repair(store: &Store) -> Result<PendingRepair, PresetError> {
    let (recovered, presets) = repair_state(store);
    let series = store.load_series_locked()?;
    let (affected_ids, affected_titles) = repair_unlinks(&series, &presets);
    Ok(PendingRepair {
        recovered,
        presets,
        affected_ids,
        affected_titles,
    })
}

/// Preview a repair as a pending change. Read-only.
pub fn preview_repair(store: &Store) -> Result<PendingRepair, PresetError> {
    let _guard = lock(store);
    build_pending_repair(store)
}

/// Titles a repair would unlink, without changing anything.
pub fn repair_preview(store: &Store) -> Result<Vec<String>, PresetError> {
    Ok(preview_repair(store)?.affected_titles)
}

/// Apply a repair under the write lock: copy the damaged main aside,
/// unlink shows first, then write the preset file. If the preset write
/// fails, the series files are put back byte for byte so a retry shows
/// the same list. Caller holds the quality lock.
fn apply_repair_locked(
    store: &Store,
    presets: &[QualityPreset],
    unlink_ids: &[String],
    titles: Vec<String>,
) -> Result<RepairOutcome, PresetError> {
    let preserved = store.preserve_quality_presets_main()?;
    let mut series = store.load_series_locked()?;
    let series_path = store.series_file_path();
    let series_snap = store.snapshot_file_pair(&series_path)?;
    for s in series.iter_mut() {
        if unlink_ids.contains(&s.id) {
            s.preset_id = None;
        }
    }
    store.save_series(&series)?;
    if let Err(e) = store.save_quality_presets(presets) {
        match store.restore_file_pair(&series_path, &series_snap) {
            Ok(()) => return Err(e.into()),
            Err(re) => {
                return Err(PresetError::PutBackFailed {
                    step: e.to_string(),
                    failures: re.failures,
                });
            }
        }
    }
    Ok(RepairOutcome {
        presets: presets.to_vec(),
        unlinked_titles: titles,
        preserved,
    })
}

/// Confirm a pending repair: rechecks recovered state, preset list and
/// affected shows under the write lock; any difference changes nothing
/// and returns the fresh pending repair to show instead.
pub fn confirm_repair(
    store: &Store,
    pending: &PendingRepair,
) -> Result<RepairConfirmResult, PresetError> {
    let _guard = lock(store);
    // Healthy or absent again (someone repaired or replaced it meanwhile):
    // write nothing at all.
    use crate::store::QualityPresetsEntry;
    match store.quality_presets_entry_locked() {
        QualityPresetsEntry::Loaded(v) => return Ok(RepairConfirmResult::NotNeeded(v)),
        QualityPresetsEntry::Missing => {
            return Ok(RepairConfirmResult::NotNeeded(Vec::new()));
        }
        _ => {}
    }
    let now = build_pending_repair(store)?;
    if now.recovered != pending.recovered
        || now.presets != pending.presets
        || now.affected_ids != pending.affected_ids
        || now.affected_titles != pending.affected_titles
    {
        return Ok(RepairConfirmResult::Changed(Box::new(now)));
    }
    Ok(RepairConfirmResult::Applied(apply_repair_locked(
        store,
        &pending.presets,
        &pending.affected_ids,
        pending.affected_titles.clone(),
    )?))
}

/// Repair a damaged preset file in one pass (preview + apply). When the
/// file is healthy this is a no-op report of the current presets.
pub fn repair_presets(store: &Store) -> Result<RepairOutcome, PresetError> {
    let _guard = lock(store);
    use crate::store::QualityPresetsEntry;
    let presets = match store.quality_presets_entry_locked() {
        QualityPresetsEntry::Loaded(v) => {
            return Ok(RepairOutcome {
                presets: v,
                unlinked_titles: Vec::new(),
                preserved: None,
            });
        }
        QualityPresetsEntry::Missing => {
            return Ok(RepairOutcome {
                presets: Vec::new(),
                unlinked_titles: Vec::new(),
                preserved: None,
            });
        }
        QualityPresetsEntry::Recovered(v) => v,
        QualityPresetsEntry::Unreadable(_) => Vec::new(),
    };
    let series = store.load_series_locked()?;
    let (unlink_ids, titles) = repair_unlinks(&series, &presets);
    apply_repair_locked(store, &presets, &unlink_ids, titles)
}

/// Trimmed name, rejecting blanks and case-insensitive duplicates.
/// `exclude_id` is the preset being renamed/edited, so keeping its own name
/// (in any case) is allowed.
pub fn validate_name(
    name: &str,
    presets: &[QualityPreset],
    exclude_id: Option<&str>,
) -> Result<String, PresetError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(PresetError::EmptyName);
    }
    let wanted = name.to_lowercase();
    if presets
        .iter()
        .any(|p| p.id != exclude_id.unwrap_or_default() && p.name.to_lowercase() == wanted)
    {
        return Err(PresetError::DuplicateName(name.to_owned()));
    }
    Ok(name.to_owned())
}

fn preset_id(name: &str, presets: &[QualityPreset]) -> String {
    let base = series_id_for(&name.to_lowercase());
    let mut id = base.clone();
    let mut n = 2;
    while presets.iter().any(|p| p.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Whether the manager form holds edits not saved into `stored` yet.
/// `stored` is `None` while creating a new preset.
pub fn form_changed(
    name: &str,
    profile: &QualityProfile,
    stored: Option<&QualityPreset>,
    staged: usize,
) -> bool {
    if staged > 0 {
        return true;
    }
    match stored {
        Some(preset) => name.trim() != preset.name || *profile != preset.profile,
        None => !name.trim().is_empty() || *profile != QualityProfile::default(),
    }
}

/// Titles of shows linked to `preset_id`, sorted by title.
pub fn linked_titles(series: &[Series], preset_id: &str) -> Vec<String> {
    let mut titles: Vec<String> = series
        .iter()
        .filter(|s| s.preset_id.as_deref() == Some(preset_id))
        .map(|s| s.title.clone())
        .collect();
    titles.sort();
    titles
}

pub fn linked_count(series: &[Series], preset_id: &str) -> usize {
    series
        .iter()
        .filter(|s| s.preset_id.as_deref() == Some(preset_id))
        .count()
}

/// Bring linked shows in line with their presets: copy the preset's values
/// into a divergent show, and clear links to presets that no longer exist
/// (values stay). Returns whether anything changed. This is what repairs a
/// save that stopped halfway, on the next load.
pub fn reconcile(series: &mut [Series], presets: &[QualityPreset]) -> bool {
    let by_id: BTreeMap<&str, &QualityProfile> = presets
        .iter()
        .map(|p| (p.id.as_str(), &p.profile))
        .collect();
    let mut changed = false;
    for s in series.iter_mut() {
        if let Some(pid) = &s.preset_id {
            match by_id.get(pid.as_str()) {
                Some(profile) => {
                    if s.profile != **profile {
                        s.profile = (*profile).clone();
                        changed = true;
                    }
                }
                None => {
                    s.preset_id = None;
                    changed = true;
                }
            }
        }
    }
    changed
}

pub fn create_preset(
    store: &Store,
    name: &str,
    profile: &QualityProfile,
) -> Result<QualityPreset, PresetError> {
    let _guard = lock(store);
    let mut presets = load_presets_checked(store)?;
    let name = validate_name(name, &presets, None)?;
    let preset = QualityPreset {
        id: preset_id(&name, &presets),
        name,
        profile: profile.clone(),
    };
    presets.push(preset.clone());
    store.save_quality_presets(&presets)?;
    Ok(preset)
}

/// Rename + new values. The preset file is saved first, then every linked
/// show; if that stops halfway, the next load syncs the shows forward again
/// (see [`reconcile`]).
pub fn update_preset(
    store: &Store,
    id: &str,
    name: &str,
    profile: &QualityProfile,
) -> Result<QualityPreset, PresetError> {
    let _guard = lock(store);
    let mut presets = load_presets_checked(store)?;
    if !presets.iter().any(|p| p.id == id) {
        return Err(PresetError::NotFound(id.to_owned()));
    }
    let name = validate_name(name, &presets, Some(id))?;
    let preset = presets.iter_mut().find(|p| p.id == id).unwrap();
    preset.name = name;
    preset.profile = profile.clone();
    let updated = preset.clone();
    store.save_quality_presets(&presets)?;

    let mut series = store.load_series_locked()?;
    let mut linked = false;
    for s in series.iter_mut() {
        if s.preset_id.as_deref() == Some(id) {
            s.profile = profile.clone();
            linked = true;
        }
    }
    if linked {
        store.save_series(&series)?;
    }
    Ok(updated)
}

/// Rename only. Links key on the stable id, and show values are untouched.
pub fn rename_preset(store: &Store, id: &str, name: &str) -> Result<QualityPreset, PresetError> {
    let _guard = lock(store);
    let mut presets = load_presets_checked(store)?;
    if !presets.iter().any(|p| p.id == id) {
        return Err(PresetError::NotFound(id.to_owned()));
    }
    let name = validate_name(name, &presets, Some(id))?;
    let preset = presets.iter_mut().find(|p| p.id == id).unwrap();
    preset.name = name;
    let renamed = preset.clone();
    store.save_quality_presets(&presets)?;
    Ok(renamed)
}

/// Shows a confirmed edit would change. Read-only: nothing is saved.
pub fn preview_edit(
    store: &Store,
    id: &str,
    _profile: &QualityProfile,
) -> Result<Vec<String>, PresetError> {
    let _guard = lock(store);
    if !store
        .load_quality_presets_locked()?
        .iter()
        .any(|p| p.id == id)
    {
        return Err(PresetError::NotFound(id.to_owned()));
    }
    Ok(linked_titles(&store.load_series_locked()?, id))
}

/// Shows a confirmed delete would unlink (their values stay). Read-only.
pub fn preview_delete(store: &Store, id: &str) -> Result<Vec<String>, PresetError> {
    let _guard = lock(store);
    if !store
        .load_quality_presets_locked()?
        .iter()
        .any(|p| p.id == id)
    {
        return Err(PresetError::NotFound(id.to_owned()));
    }
    Ok(linked_titles(&store.load_series_locked()?, id))
}

/// A preset change the user has been shown and is about to confirm: the
/// previewed values plus the affected shows at preview time. Confirming
/// applies exactly these values, and only if the affected set is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPresetChange {
    pub preset_id: String,
    pub name: String,
    /// `None` means delete the preset.
    pub profile: Option<QualityProfile>,
    /// The preset as previewed; if the stored preset differs at confirm
    /// time (renamed, recreated, restored meanwhile) nothing is applied.
    pub original: Option<QualityPreset>,
    pub affected_ids: Vec<String>,
    pub affected_titles: Vec<String>,
}

impl PendingPresetChange {
    pub fn is_delete(&self) -> bool {
        self.profile.is_none()
    }

    pub fn confirm_text(&self) -> String {
        // Always name the preset as stored now (taken when this pending
        // change was built); a rename proposed by this edit shows both.
        let current = self
            .original
            .as_ref()
            .map(|o| o.name.as_str())
            .unwrap_or(self.name.as_str());
        if self.profile.is_some() {
            let heading = if self.name != current {
                format!("Save changes to \"{current}\" as \"{}\"?", self.name)
            } else {
                format!("Save changes to \"{current}\"?")
            };
            if self.affected_titles.is_empty() {
                format!("{heading} No shows use it, so only the preset itself changes.")
            } else {
                format!(
                    "{heading} This updates the quality values of: {}.",
                    self.affected_titles.join(", ")
                )
            }
        } else if self.affected_titles.is_empty() {
            format!("Delete \"{current}\"? No shows use it.")
        } else {
            format!(
                "Delete \"{current}\"? These shows keep their current quality values and become Custom: {}.",
                self.affected_titles.join(", ")
            )
        }
    }
}

/// What changed between preview and confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetChangeKind {
    Renamed,
    ValuesChanged,
    Deleted,
    ShowsChanged,
}

/// Outcome of confirming a pending change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmResult {
    /// Applied; carries the affected titles.
    Applied(Vec<String>),
    /// Something changed since preview: nothing was applied. `pending` is
    /// the fresh change to ask about instead; `None` for `Deleted` (there
    /// is nothing left to confirm).
    Changed {
        kind: PresetChangeKind,
        pending: Option<Box<PendingPresetChange>>,
    },
}

/// The second question's text when the preset or its shows changed since
/// preview, built from what changed and the fresh pending change.
pub fn changed_confirm_text(kind: &PresetChangeKind, pending: &PendingPresetChange) -> String {
    match kind {
        PresetChangeKind::Renamed => {
            let now = pending
                .original
                .as_ref()
                .map(|p| p.name.as_str())
                .unwrap_or("");
            format!(
                "The preset was renamed to \"{now}\". {}",
                pending.confirm_text()
            )
        }
        PresetChangeKind::ValuesChanged => format!(
            "The preset's quality values changed since you were asked. {}",
            pending.confirm_text()
        ),
        PresetChangeKind::ShowsChanged => format!(
            "The shows using this preset changed while you were deciding. {}",
            pending.confirm_text()
        ),
        PresetChangeKind::Deleted => "That preset was deleted meanwhile.".to_owned(),
    }
}

fn affected_of(series: &[Series], preset_id: &str) -> (Vec<String>, Vec<String>) {
    let mut ids: Vec<String> = series
        .iter()
        .filter(|s| s.preset_id.as_deref() == Some(preset_id))
        .map(|s| s.id.clone())
        .collect();
    ids.sort();
    (ids, linked_titles(series, preset_id))
}

fn build_pending(
    store: &Store,
    id: &str,
    name: String,
    profile: Option<QualityProfile>,
) -> Result<PendingPresetChange, PresetError> {
    let presets = load_presets_checked(store)?;
    let Some(original) = presets.iter().find(|p| p.id == id).cloned() else {
        return Err(PresetError::NotFound(id.to_owned()));
    };
    let series = store.load_series_locked()?;
    let (affected_ids, affected_titles) = affected_of(&series, id);
    Ok(PendingPresetChange {
        preset_id: id.to_owned(),
        name,
        profile,
        original: Some(original),
        affected_ids,
        affected_titles,
    })
}

/// Preview a values+name edit as a pending change. Read-only.
pub fn preview_preset_change(
    store: &Store,
    id: &str,
    name: &str,
    profile: &QualityProfile,
) -> Result<PendingPresetChange, PresetError> {
    let _guard = lock(store);
    build_pending(store, id, name.trim().to_owned(), Some(profile.clone()))
}

/// Preview deleting a preset as a pending change. Read-only.
pub fn preview_preset_delete(store: &Store, id: &str) -> Result<PendingPresetChange, PresetError> {
    let _guard = lock(store);
    let presets = load_presets_checked(store)?;
    let Some(preset) = presets.iter().find(|p| p.id == id) else {
        return Err(PresetError::NotFound(id.to_owned()));
    };
    let name = preset.name.clone();
    build_pending(store, id, name, None)
}

/// Confirm a pending change under the write lock: rechecks the affected
/// ids and titles; when they changed, applies nothing and returns the new
/// pending change to ask about instead.
pub fn confirm_preset_change(
    store: &Store,
    pending: &PendingPresetChange,
) -> Result<ConfirmResult, PresetError> {
    let _guard = lock(store);
    let mut presets = load_presets_checked(store)?;
    let id = pending.preset_id.as_str();
    let Some(current) = presets.iter().find(|p| p.id == id).cloned() else {
        return Ok(ConfirmResult::Changed {
            kind: PresetChangeKind::Deleted,
            pending: None,
        });
    };
    let mut series = store.load_series_locked()?;
    let (ids, titles) = affected_of(&series, id);
    let preset_changed = Some(&current) != pending.original.as_ref();
    if preset_changed || ids != pending.affected_ids || titles != pending.affected_titles {
        let kind = if preset_changed {
            let renamed = pending
                .original
                .as_ref()
                .is_some_and(|o| o.name != current.name);
            if renamed {
                PresetChangeKind::Renamed
            } else {
                PresetChangeKind::ValuesChanged
            }
        } else {
            PresetChangeKind::ShowsChanged
        };
        return Ok(ConfirmResult::Changed {
            kind,
            pending: Some(Box::new(PendingPresetChange {
                preset_id: pending.preset_id.clone(),
                name: pending.name.clone(),
                profile: pending.profile.clone(),
                original: Some(current),
                affected_ids: ids,
                affected_titles: titles,
            })),
        });
    }
    match &pending.profile {
        Some(profile) => {
            let name = validate_name(&pending.name, &presets, Some(id))?;
            let preset = presets.iter_mut().find(|p| p.id == id).unwrap();
            preset.name = name;
            preset.profile = profile.clone();
            store.save_quality_presets(&presets)?;
            for s in series.iter_mut() {
                if s.preset_id.as_deref() == Some(id) {
                    s.profile = profile.clone();
                }
            }
            if !ids.is_empty() {
                store.save_series(&series)?;
            }
        }
        None => {
            for s in series.iter_mut() {
                if s.preset_id.as_deref() == Some(id) {
                    s.preset_id = None;
                }
            }
            let presets_after: Vec<QualityPreset> =
                presets.iter().filter(|p| p.id != id).cloned().collect();
            save_series_then(store, &series, || {
                store.save_quality_presets(&presets_after)?;
                Ok(())
            })?;
        }
    }
    Ok(ConfirmResult::Applied(titles))
}

/// Save shows, then run `then`; if `then` fails, put the series files
/// back byte for byte so the unlink/delete can be retried as previewed.
fn save_series_then<F>(store: &Store, series: &[Series], then: F) -> Result<(), PresetError>
where
    F: FnOnce() -> Result<(), PresetError>,
{
    let path = store.series_file_path();
    let snap = store.snapshot_file_pair(&path)?;
    store.save_series(series)?;
    if let Err(e) = then() {
        match store.restore_file_pair(&path, &snap) {
            Ok(()) => return Err(e),
            Err(re) => {
                return Err(PresetError::PutBackFailed {
                    step: e.to_string(),
                    failures: re.failures,
                });
            }
        }
    }
    Ok(())
}

/// Delete the preset. Linked shows keep their values and are unlinked first,
/// so stopping halfway leaves unlinked shows next to a preset that no longer
/// does anything, never shows pointing at a preset whose values they lack.
pub fn delete_preset(store: &Store, id: &str) -> Result<Vec<String>, PresetError> {
    let _guard = lock(store);
    let presets = load_presets_checked(store)?;
    if !presets.iter().any(|p| p.id == id) {
        return Err(PresetError::NotFound(id.to_owned()));
    }
    let mut series = store.load_series_locked()?;
    let affected = linked_titles(&series, id);
    for s in series.iter_mut() {
        if s.preset_id.as_deref() == Some(id) {
            s.preset_id = None;
        }
    }
    save_series_then(store, &series, || {
        let remaining: Vec<QualityPreset> =
            presets.iter().filter(|p| p.id != id).cloned().collect();
        store.save_quality_presets(&remaining)?;
        Ok(())
    })?;
    Ok(affected)
}

/// Copy the preset's values into the given shows and link them. Returns the
/// affected titles in input order. Fails without changing anything when a
/// show id is unknown.
pub fn assign_preset(
    store: &Store,
    id: &str,
    series_ids: &[String],
) -> Result<Vec<String>, PresetError> {
    let _guard = lock(store);
    let presets = load_presets_checked(store)?;
    let Some(preset) = presets.iter().find(|p| p.id == id) else {
        return Err(PresetError::NotFound(id.to_owned()));
    };
    let mut series = store.load_series_locked()?;
    let mut indices = Vec::with_capacity(series_ids.len());
    for sid in series_ids {
        match series.iter().position(|s| &s.id == sid) {
            Some(i) => indices.push(i),
            None => return Err(PresetError::SeriesNotFound(sid.clone())),
        }
    }
    let mut affected = Vec::new();
    for i in indices {
        let s = &mut series[i];
        s.profile = preset.profile.clone();
        s.preset_id = Some(id.to_owned());
        affected.push(s.title.clone());
    }
    store.save_series(&series)?;
    Ok(affected)
}

/// Apply tick-list changes in one transaction: each `(series_id, wanted)`
/// links the show to the preset (copying its values) or unlinks it (values
/// kept). One series save for all, or none when any show is unknown.
pub fn apply_preset_shows(
    store: &Store,
    id: &str,
    desired: &[(String, bool)],
) -> Result<Vec<String>, PresetError> {
    let _guard = lock(store);
    let presets = load_presets_checked(store)?;
    let Some(preset) = presets.iter().find(|p| p.id == id) else {
        return Err(PresetError::NotFound(id.to_owned()));
    };
    let mut series = store.load_series_locked()?;
    let mut indices = Vec::with_capacity(desired.len());
    for (sid, _) in desired {
        match series.iter().position(|s| &s.id == sid) {
            Some(i) => indices.push(i),
            None => return Err(PresetError::SeriesNotFound(sid.clone())),
        }
    }
    let mut affected = Vec::new();
    for (i, (_, want)) in indices.into_iter().zip(desired.iter()) {
        let s = &mut series[i];
        if *want {
            s.profile = preset.profile.clone();
            s.preset_id = Some(id.to_owned());
        } else {
            s.preset_id = None;
        }
        affected.push(s.title.clone());
    }
    store.save_series(&series)?;
    Ok(affected)
}

/// Clear one show's link, keeping its current values.
pub fn unlink_series(store: &Store, series_id: &str) -> Result<bool, PresetError> {
    let _guard = lock(store);
    let mut series = store.load_series_locked()?;
    let Some(s) = series.iter_mut().find(|s| s.id == series_id) else {
        return Err(PresetError::SeriesNotFound(series_id.to_owned()));
    };
    if s.preset_id.is_none() {
        return Ok(false);
    }
    s.preset_id = None;
    store.save_series(&series)?;
    Ok(true)
}
