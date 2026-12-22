//! Safe relocation for Set location (PT-12): copy, verify, commit, clean up.
//!
//! A journal in the store makes an interrupted move recoverable after a
//! restart. Originals are never overwritten or deleted until the destination
//! has been verified and the engine has committed the new location.

use crate::store::{Store, StoreError};
use crate::verification;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelocationPhase {
    Copying,
    Verified,
    /// The destination is verified and the engine is about to point at it.
    Committing,
    Committed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelocationJournal {
    pub job_id: String,
    pub old_base: String,
    pub new_base: String,
    pub files: Vec<String>,
    pub phase: RelocationPhase,
    #[serde(default)]
    pub copied: Vec<String>,
    #[serde(default)]
    pub created_dirs: Vec<String>,
    /// New `output_dir` the job will use after commit; recovery compares it
    /// with the saved resume to tell a committed move from a rolled-back one.
    #[serde(default)]
    pub new_output_dir: String,
}

/// Serialize in-process moves so the single recovery journal is never
/// overwritten by two concurrent relocations (menu + autorun completion).
pub fn move_guard() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Torrent bytes + selected file indexes used to verify a destination.
pub struct VerifySource<'a> {
    pub bytes: &'a [u8],
    pub selected: Option<&'a HashSet<usize>>,
}

/// Normalize a path to an absolute, case-folded form for overlap checks.
pub fn normalize_path(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if cfg!(windows) {
        out.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    } else {
        out.to_string_lossy()
            .trim_end_matches(std::path::MAIN_SEPARATOR)
            .to_owned()
    }
}

/// True when the two paths are equal or one contains the other.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let a = normalize_path(a);
    let b = normalize_path(b);
    if a == b {
        return true;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let nested = |outer: &str, inner: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with(sep))
    };
    nested(&a, &b) || nested(&b, &a)
}

fn safe_relative(path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if path.trim().is_empty() || p.is_absolute() {
        return Err(format!("unsafe relative path: {path}"));
    }
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            _ => return Err(format!("unsafe relative path: {path}")),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(format!("unsafe relative path: {path}"));
    }
    Ok(out)
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// File indexes that are BEP 47 padding entries (never written to disk).
pub fn padding_indexes(torrent_bytes: &[u8]) -> HashSet<usize> {
    let Ok(meta) = librqbit::torrent_from_bytes(torrent_bytes) else {
        return HashSet::new();
    };
    let Ok(validated) = meta.info.data.validate() else {
        return HashSet::new();
    };
    validated
        .iter_file_details()
        .enumerate()
        .filter(|(_, fd)| fd.attrs().padding)
        .map(|(index, _)| index)
        .collect()
}

/// Reject any destination file that already exists (never overwrite).
pub fn ensure_destination_free(
    new_base: &Path,
    files: &[String],
    skip: Option<&HashSet<usize>>,
    padding: Option<&HashSet<usize>>,
) -> Result<(), String> {
    for (index, rel) in files.iter().enumerate() {
        if padding.is_some_and(|set| set.contains(&index)) {
            continue;
        }
        if skip.is_some_and(|set| !set.contains(&index)) {
            continue;
        }
        let relative = safe_relative(rel)?;
        let dest = new_base.join(&relative);
        if path_exists(&dest) {
            return Err(format!(
                "destination already contains {} (nothing was overwritten)",
                dest.display()
            ));
        }
        // A parent component that is an existing file would block the copy.
        let mut parent = dest.parent();
        while let Some(p) = parent {
            if p == new_base {
                break;
            }
            if p.is_file() {
                return Err(format!(
                    "destination path conflicts with a file: {}",
                    p.display()
                ));
            }
            parent = p.parent();
        }
    }
    Ok(())
}

/// True when any selected destination file path would land on a source file
/// path. This allows moving a single-file torrent from `Downloads` into
/// `Downloads\Completed` while still rejecting same-folder moves and true
/// path collisions.
pub fn destinations_overlap_sources(
    old_base: &Path,
    new_base: &Path,
    files: &[String],
    selected: Option<&HashSet<usize>>,
    padding: Option<&HashSet<usize>>,
) -> bool {
    let mut sources = HashSet::new();
    for (index, rel) in files.iter().enumerate() {
        if padding.is_some_and(|set| set.contains(&index)) {
            continue;
        }
        if let Ok(relative) = safe_relative(rel) {
            sources.insert(normalize_path(&old_base.join(relative)));
        }
    }
    for (index, rel) in files.iter().enumerate() {
        if padding.is_some_and(|set| set.contains(&index)) {
            continue;
        }
        if selected.is_some_and(|set| !set.contains(&index)) {
            continue;
        }
        if let Ok(relative) = safe_relative(rel) {
            let dest = normalize_path(&new_base.join(relative));
            if sources.contains(&dest) {
                return true;
            }
        }
    }
    false
}

fn create_dirs_tracked(dir: &Path, created: &mut Vec<String>) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.is_dir() {
            break;
        }
        missing.push(p.to_path_buf());
        cur = p.parent();
    }
    fs::create_dir_all(dir)?;
    for p in missing.into_iter().rev() {
        created.push(p.to_string_lossy().into_owned());
    }
    Ok(())
}

fn cleanup_destination(journal: &RelocationJournal) {
    let new_base = Path::new(&journal.new_base);
    for rel in journal.copied.iter().rev() {
        if let Ok(relative) = safe_relative(rel) {
            let dest = new_base.join(relative);
            let _ = fs::remove_file(&dest);
        }
    }
    let mut dirs: Vec<PathBuf> = journal.created_dirs.iter().map(PathBuf::from).collect();
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in dirs {
        let _ = fs::remove_dir(&dir);
    }
}

fn cleanup_originals(old_base: &Path, files: &[String]) {
    for rel in files {
        if let Ok(relative) = safe_relative(rel) {
            let src = old_base.join(relative);
            let _ = fs::remove_file(&src);
        }
    }
    // Remove now-empty directories below old_base (never old_base itself).
    let mut dirs: Vec<PathBuf> = files
        .iter()
        .filter_map(|rel| safe_relative(rel).ok())
        .filter_map(|rel| old_base.join(rel).parent().map(Path::to_path_buf))
        .collect();
    dirs.sort_by_key(|p| (std::cmp::Reverse(p.components().count()), p.clone()));
    dirs.dedup();
    for dir in dirs {
        if dir != old_base && dir.starts_with(old_base) {
            let _ = fs::remove_dir(&dir);
        }
    }
}

fn save_journal(store: &Store, journal: &RelocationJournal) -> Result<(), String> {
    store
        .save_relocation_journal(journal)
        .map_err(|e| format!("cannot save relocation journal: {e}"))
}

/// Copy files from `old_base` to `new_base`, verify the destination and leave
/// the new files staged in the `Verified` phase. Originals are untouched.
pub fn copy_and_verify(
    store: &Store,
    job_id: &str,
    old_base: &Path,
    new_base: &Path,
    files: &[String],
    verify: Option<&VerifySource<'_>>,
    new_output_dir: &str,
) -> Result<RelocationJournal, String> {
    let selected = verify.and_then(|v| v.selected);
    let padding = verify.map(|v| padding_indexes(v.bytes)).unwrap_or_default();
    if destinations_overlap_sources(old_base, new_base, files, selected, Some(&padding)) {
        return Err("destination overlaps the current location".to_owned());
    }
    ensure_destination_free(new_base, files, selected, Some(&padding))?;
    let mut journal = RelocationJournal {
        job_id: job_id.to_owned(),
        old_base: old_base.to_string_lossy().into_owned(),
        new_base: new_base.to_string_lossy().into_owned(),
        files: files.to_vec(),
        phase: RelocationPhase::Copying,
        copied: Vec::new(),
        created_dirs: Vec::new(),
        new_output_dir: new_output_dir.to_owned(),
    };
    save_journal(store, &journal)?;
    let copy_result = (|| -> Result<(), String> {
        for (index, rel) in files.iter().enumerate() {
            if padding.contains(&index) {
                continue;
            }
            if selected.is_some_and(|set| !set.contains(&index)) {
                continue;
            }
            let relative = safe_relative(rel)?;
            let src = old_base.join(&relative);
            let dest = new_base.join(&relative);
            if !src.is_file() {
                return Err(format!("source file is missing: {}", src.display()));
            }
            if let Some(parent) = dest.parent() {
                create_dirs_tracked(parent, &mut journal.created_dirs)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            // Copy to a sibling temp name first, then rename into place.
            let file_name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".to_owned());
            let tmp = dest.with_file_name(format!(".{file_name}.pixeltorrent-part"));
            let _ = fs::remove_file(&tmp);
            let copied_one = (|| -> Result<(), String> {
                {
                    let mut input = fs::File::open(&src)
                        .map_err(|e| format!("cannot open {}: {e}", src.display()))?;
                    let mut output = fs::File::create(&tmp)
                        .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
                    let mut buf = vec![0u8; 1024 * 1024];
                    loop {
                        let n = input
                            .read(&mut buf)
                            .map_err(|e| format!("cannot read {}: {e}", src.display()))?;
                        if n == 0 {
                            break;
                        }
                        output
                            .write_all(&buf[..n])
                            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
                    }
                    output
                        .sync_all()
                        .map_err(|e| format!("cannot sync {}: {e}", tmp.display()))?;
                }
                fs::rename(&tmp, &dest)
                    .map_err(|e| format!("cannot finish {}: {e}", dest.display()))?;
                Ok(())
            })();
            if let Err(e) = copied_one {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            journal.copied.push(rel.clone());
            save_journal(store, &journal)?;
        }
        Ok(())
    })();
    if let Err(e) = copy_result {
        cleanup_destination(&journal);
        let _ = store.clear_relocation_journal();
        return Err(e);
    }

    if let Some(source) = verify {
        match verification::verify_torrent(source.bytes, new_base, source.selected) {
            Ok(report) if report.complete => {}
            Ok(report) => {
                let msg = format!(
                    "destination verification failed: {}. Original files were kept.",
                    report.summary()
                );
                cleanup_destination(&journal);
                let _ = store.clear_relocation_journal();
                return Err(msg);
            }
            Err(e) => {
                cleanup_destination(&journal);
                let _ = store.clear_relocation_journal();
                return Err(format!(
                    "destination verification failed: {e}. Original files were kept."
                ));
            }
        }
    }
    journal.phase = RelocationPhase::Verified;
    save_journal(store, &journal)?;
    Ok(journal)
}

/// Write the committing phase before the engine switches the job to the new
/// folder. If the app dies after this, recovery checks the saved resume to
/// decide whether to finish the move or roll the destination back.
pub fn mark_committing(store: &Store, journal: &mut RelocationJournal) -> Result<(), String> {
    let mut next = journal.clone();
    next.phase = RelocationPhase::Committing;
    save_journal(store, &next)?;
    *journal = next;
    Ok(())
}

/// Mark the relocation committed (the engine now points at the new folder),
/// then remove the originals and the journal.
pub fn commit_and_cleanup(store: &Store, mut journal: RelocationJournal) -> Result<(), String> {
    journal.phase = RelocationPhase::Committed;
    save_journal(store, &journal)?;
    // Only files actually copied (selected content) are removed from the old
    // location; unselected files there are left untouched.
    cleanup_originals(Path::new(&journal.old_base), &journal.copied);
    store
        .clear_relocation_journal()
        .map_err(|e| format!("relocation finished but journal cleanup failed: {e}"))
}

fn resume_uses_new_location(store: &Store, journal: &RelocationJournal) -> bool {
    if journal.new_output_dir.trim().is_empty() {
        return false;
    }
    let Ok(bytes) = store.load_resume(&journal.job_id) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value
        .get("output_dir")
        .and_then(|v| v.as_str())
        .is_some_and(|dir| {
            normalize_path(Path::new(dir)) == normalize_path(Path::new(&journal.new_output_dir))
        })
}

/// Recover an interrupted relocation after restart.
/// - Copying/Verified: delete partial destination files; originals stay put.
/// - Committing: finish the move if the saved resume already points at the
///   new folder, otherwise roll the destination back.
/// - Committed: finish deleting originals (the engine already moved).
pub fn recover_pending(store: &Store) -> Result<Option<String>, StoreError> {
    let Some(journal) = store.load_relocation_journal()? else {
        return Ok(None);
    };
    let note = match journal.phase {
        RelocationPhase::Copying | RelocationPhase::Verified => {
            cleanup_destination(&journal);
            format!(
                "rolled back interrupted move of job {} (original location kept)",
                journal.job_id
            )
        }
        RelocationPhase::Committing => {
            if resume_uses_new_location(store, &journal) {
                cleanup_originals(Path::new(&journal.old_base), &journal.copied);
                format!("finished cleaning old files for job {}", journal.job_id)
            } else {
                cleanup_destination(&journal);
                format!(
                    "rolled back interrupted move of job {} (original location kept)",
                    journal.job_id
                )
            }
        }
        RelocationPhase::Committed => {
            cleanup_originals(Path::new(&journal.old_base), &journal.copied);
            format!("finished cleaning old files for job {}", journal.job_id)
        }
    };
    store.clear_relocation_journal()?;
    Ok(Some(note))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_detects_equal_and_nested() {
        assert!(paths_overlap(Path::new("C:/a/b"), Path::new("C:/a/b")));
        assert!(paths_overlap(Path::new("C:/a/b"), Path::new("C:/a/b/c")));
        assert!(paths_overlap(Path::new("C:/a/b/c"), Path::new("C:/a/b")));
        assert!(!paths_overlap(Path::new("C:/a/b"), Path::new("C:/a/bc")));
        assert!(!paths_overlap(Path::new("C:/a/b"), Path::new("C:/x/y")));
    }

    #[test]
    fn relative_paths_must_stay_inside() {
        assert!(safe_relative("a/b.mkv").is_ok());
        assert!(safe_relative("../escape").is_err());
        assert!(safe_relative("C:/abs").is_err());
        assert!(safe_relative("").is_err());
    }
}
