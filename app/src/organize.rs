//! Post-download library organization: pick the primary video file and
//! place a copy (or hardlink) of it under the library root.
//!
//! Source files are never moved or deleted: seeding must continue.
//! Destinations are never overwritten: existing files get ` (2)` suffixes
//! via [`crate::library::plan_destination`].

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::library::{self, LibraryError, OrganizeMode, TemplateVars};

/// What to do with a finished download. `Off` disables post-processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PostDownloadMode {
    #[default]
    Off,
    Copy,
    Hardlink,
}

/// Which placement actually happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActualMode {
    Copy,
    Hardlink,
}

/// Candidate file inside a finished torrent, relative to the download dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoCandidate {
    pub relative_path: PathBuf,
    pub size_bytes: u64,
}

impl VideoCandidate {
    pub fn new(relative_path: impl Into<PathBuf>, size_bytes: u64) -> Self {
        Self {
            relative_path: relative_path.into(),
            size_bytes,
        }
    }
}

/// Result of placing one file into the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizeOutcome {
    pub destination: PathBuf,
    pub mode_used: ActualMode,
    pub fell_back: bool,
}

/// Typed failures for post-download organization.
#[derive(Debug)]
pub enum OrganizeError {
    SourceMissing(String),
    NotAFile(String),
    DestinationExists(String),
    UnsafePath(String),
    Library(LibraryError),
    Io(io::Error),
}

impl fmt::Display for OrganizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceMissing(s) => write!(f, "source missing: {s}"),
            Self::NotAFile(s) => write!(f, "not a file: {s}"),
            Self::DestinationExists(s) => write!(f, "destination exists: {s}"),
            Self::UnsafePath(s) => write!(f, "unsafe path: {s}"),
            Self::Library(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for OrganizeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Library(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<LibraryError> for OrganizeError {
    fn from(e: LibraryError) -> Self {
        match e {
            // plan_destination may report a collision when the name space is
            // exhausted; surface it as DestinationExists.
            LibraryError::Collision(s) => Self::DestinationExists(s),
            LibraryError::UnsafePath(s) => Self::UnsafePath(s),
            other => Self::Library(other),
        }
    }
}

impl From<io::Error> for OrganizeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

const VIDEO_EXTS: &[&str] = &["mkv", "mp4", "avi", "webm", "ts", "m4v", "mov"];

/// Client temp suffixes (`foo.mkv.part`, `foo.mkv.!qB`) are not real videos.
pub fn is_ignored_temp_name(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.ends_with(".part") || name.ends_with("!qb")
}

fn file_ext_lower(path: &Path) -> Option<String> {
    // A name like `a.mkv.part` reports extension `part` here, which is not a
    // video extension, so temp files are excluded even without the explicit
    // `is_ignored_temp_name` check. Keep both: the check documents intent and
    // covers odd cases like bare `!qB` suffixes.
    if is_ignored_temp_name(path) {
        return None;
    }
    path.extension()
        .and_then(OsStr::to_str)
        .map(|e| e.to_ascii_lowercase())
}

fn is_video(path: &Path) -> bool {
    match file_ext_lower(path) {
        Some(e) => VIDEO_EXTS.contains(&e.as_str()),
        None => false,
    }
}

/// Largest video file wins. Ties break by shortest path, then lexicographic.
pub fn pick_primary_video(files: &[VideoCandidate]) -> Option<&VideoCandidate> {
    files
        .iter()
        .filter(|c| is_video(&c.relative_path))
        .max_by(|a, b| {
            a.size_bytes.cmp(&b.size_bytes).then_with(|| {
                // Larger `max_by` wins, so reverse the "smaller is better"
                // tiebreakers: fewer components / shorter string / smaller
                // lexicographic order must compare Greater.
                b.relative_path
                    .components()
                    .count()
                    .cmp(&a.relative_path.components().count())
                    .then_with(|| {
                        b.relative_path
                            .as_os_str()
                            .len()
                            .cmp(&a.relative_path.as_os_str().len())
                    })
                    .then_with(|| b.relative_path.cmp(&a.relative_path))
            })
        })
}

/// True only for cross-device link failures: the one case where falling
/// back from hardlink to copy is correct. Permission, link-limit and other
/// errors must surface instead of silently copying.
pub fn is_cross_device_error(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    // Windows ERROR_NOT_SAME_DEVICE; the kind mapping is not reliable there.
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(17)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Render `template` then place `source` at the planned destination.
pub fn organize_file(
    source: &Path,
    library_root: &Path,
    template: &str,
    vars: &TemplateVars,
    mode: PostDownloadMode,
) -> Result<Option<OrganizeOutcome>, OrganizeError> {
    if mode == PostDownloadMode::Off {
        return Ok(None);
    }
    let relative = library::render_relative_path(template, vars)?;
    let actual = match mode {
        PostDownloadMode::Off => unreachable!("checked above"),
        PostDownloadMode::Copy => ActualMode::Copy,
        PostDownloadMode::Hardlink => ActualMode::Hardlink,
    };
    organize_path(source, library_root, &relative, actual)
}

/// Lower-level placement when the caller already rendered `relative`.
pub fn organize_path(
    source: &Path,
    library_root: &Path,
    relative: &Path,
    mode: ActualMode,
) -> Result<Option<OrganizeOutcome>, OrganizeError> {
    let meta = fs::symlink_metadata(source).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            OrganizeError::SourceMissing(source.display().to_string())
        } else {
            OrganizeError::Io(e)
        }
    })?;
    if !meta.is_file() {
        return Err(OrganizeError::NotAFile(source.display().to_string()));
    }
    // Source == destination: nothing to do. Canonicalize when possible so
    // case/`..`/symlink spellings of the same file still hit the no-op.
    let planned = library::plan_destination(
        source,
        library_root,
        relative,
        OrganizeMode::Hardlink,
        |p| p.exists(),
    )?;
    if same_file(&planned.destination, source) {
        return Ok(None);
    }
    if let Some(parent) = planned.destination.parent() {
        fs::create_dir_all(parent)?;
    }
    match mode {
        ActualMode::Copy => {
            copy_new(source, &planned.destination).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    OrganizeError::DestinationExists(planned.destination.display().to_string())
                } else {
                    OrganizeError::Io(e)
                }
            })?;
            Ok(Some(OrganizeOutcome {
                destination: planned.destination,
                mode_used: ActualMode::Copy,
                fell_back: false,
            }))
        }
        ActualMode::Hardlink => {
            match fs::hard_link(source, &planned.destination) {
                Ok(()) => Ok(Some(OrganizeOutcome {
                    destination: planned.destination,
                    mode_used: ActualMode::Hardlink,
                    fell_back: false,
                })),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(
                    OrganizeError::DestinationExists(planned.destination.display().to_string()),
                ),
                // Only cross-device links fall back to a copy; permission,
                // link-limit and other errors surface to the caller. The copy
                // itself uses create-new temp+publish so a racy rival still
                // reports DestinationExists, never overwrite.
                Err(e) if is_cross_device_error(&e) => {
                    copy_new(source, &planned.destination).map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            OrganizeError::DestinationExists(
                                planned.destination.display().to_string(),
                            )
                        } else {
                            OrganizeError::Io(e)
                        }
                    })?;
                    Ok(Some(OrganizeOutcome {
                        destination: planned.destination,
                        mode_used: ActualMode::Copy,
                        fell_back: true,
                    }))
                }
                Err(e) => Err(OrganizeError::Io(e)),
            }
        }
    }
}

fn same_file(dest: &Path, source: &Path) -> bool {
    if dest == source {
        return true;
    }
    match (fs::canonicalize(dest), fs::canonicalize(source)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Copy without ever overwriting or exposing a partial file at the final
/// name: bytes go to a create_new temp file in the destination directory
/// (same volume, so the publish step cannot hit cross-device errors), then
/// the temp file is hard-linked onto the final name. The link fails with
/// AlreadyExists if a rival appeared after planning, which is the
/// no-overwrite guarantee `fs::rename` cannot give on Windows (it replaces
/// the target). The temp file is removed on every path.
fn copy_new(source: &Path, dest: &Path) -> io::Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let base = dest
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let tmp = dest.with_file_name(format!(
        ".{base}.pixeltorrent-tmp-{}-{}",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let copy = (|| {
        let reader = fs::File::open(source)?;
        let mut writer = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let result = io::copy(&mut std::io::BufReader::new(reader), &mut writer)
            .and_then(|_| writer.sync_all());
        drop(writer);
        result.map(|_| ())
    })();
    if let Err(e) = copy {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::hard_link(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        // Windows may report an existing destination as PermissionDenied
        // rather than AlreadyExists. Keep collision errors consistent.
        if fs::symlink_metadata(dest).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, e));
        }
        return Err(e);
    }
    let _ = fs::remove_file(&tmp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_collision_returns_exists_when_planning_lost_race() {
        // plan_destination uses the caller-supplied `exists`; a real
        // filesystem race (file appears between planning and copy) must still
        // surface AlreadyExists instead of overwriting. Simulate here via a
        // pre-existing destination on disk.
        let dir = std::env::temp_dir().join(format!(
            "pixeltorrent-org-unit-{}-{}",
            std::process::id(),
            "race"
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.mkv");
        let dest = dir.join("b.mkv");
        fs::write(&src, b"x").unwrap();
        fs::write(&dest, b"taken").unwrap();
        let err = copy_new(&src, &dest).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"taken");
        let _ = fs::remove_dir_all(&dir);
    }
}
