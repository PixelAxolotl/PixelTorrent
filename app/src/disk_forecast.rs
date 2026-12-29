//! Free space per drive once the unfinished downloads are done.
//!
//! The engine lists what each download still has to write
//! (`Engine::space_needs`). Looking at the files and drives can be slow, so
//! `forecast` runs without any lock.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// One unfinished download.
#[derive(Debug, Clone)]
pub struct SpaceNeed {
    pub name: String,
    pub dir: PathBuf,
    pub remaining: Remaining,
}

#[derive(Debug, Clone)]
pub enum Remaining {
    /// A magnet link whose file list is not known yet.
    Unknown,
    /// Not opened yet: what is missing by the saved progress.
    Bytes(u64),
    /// The selected files.
    Files(Vec<NeedFile>),
}

#[derive(Debug, Clone)]
pub struct NeedFile {
    pub path: PathBuf,
    pub len: u64,
    /// Checked bytes.
    pub have: u64,
}

impl Remaining {
    fn bytes(&self) -> Option<u64> {
        match self {
            Remaining::Unknown => None,
            Remaining::Bytes(bytes) => Some(*bytes),
            // A file being checked, or on a drive without sparse files, takes
            // up space that is not progress yet.
            Remaining::Files(files) => Some(
                files
                    .iter()
                    .map(|f| f.len.saturating_sub(f.have.max(allocated(&f.path))))
                    .sum(),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Tells drives apart.
    pub key: String,
    pub label: String,
    pub free: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveForecast {
    pub label: String,
    /// `None` when the drive could not be read.
    pub free: Option<u64>,
    /// Bytes still to be written, without the downloads in `unknown`.
    pub needed: u64,
    /// Downloads whose size is not known yet.
    pub unknown: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Enough,
    /// Fits, but leaves only this much: below the limit that pauses downloads.
    Low(u64),
    /// Too small by this much.
    Short(u64),
}

impl DriveForecast {
    /// Free space after the downloads; negative when they do not fit.
    pub fn left(&self) -> Option<i64> {
        let signed = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        Some(signed(self.free?).saturating_sub(signed(self.needed)))
    }

    /// `reserve` is the free space below which downloads are paused.
    pub fn level(&self, reserve: u64) -> Level {
        match self.left() {
            Some(left) if self.needed > 0 && left < 0 => Level::Short(left.unsigned_abs()),
            Some(left) if self.needed > 0 && left.unsigned_abs() < reserve => {
                Level::Low(left.unsigned_abs())
            }
            _ => Level::Enough,
        }
    }

    /// A warning for the toolbar, when the downloads do not fit.
    pub fn warning(&self, reserve: u64) -> Option<String> {
        use crate::quiet::fmt_bytes;
        match self.level(reserve) {
            Level::Enough => None,
            Level::Low(left) => Some(format!(
                "{} will be nearly full: {} left",
                self.label,
                fmt_bytes(left)
            )),
            Level::Short(more) => Some(format!("{} needs {} more", self.label, fmt_bytes(more))),
        }
    }
}

/// Add up `needs` per drive. The drive of `save_dir` comes first and is always
/// listed. `probe` looks up the drive of a folder.
pub fn forecast(
    needs: &[SpaceNeed],
    save_dir: &Path,
    probe: &mut dyn FnMut(&Path) -> Option<Volume>,
) -> Vec<DriveForecast> {
    let mut rows: Vec<DriveForecast> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut row_of = |rows: &mut Vec<DriveForecast>, dir: &Path| {
        let volume = probe(dir);
        // Folders on one unreadable drive still share a row.
        let shown = match &volume {
            Some(_) => String::new(),
            None => drive_name(dir),
        };
        let key = volume.as_ref().map_or_else(
            || {
                if cfg!(windows) {
                    shown.to_lowercase()
                } else {
                    shown.clone()
                }
            },
            |v| v.key.clone(),
        );
        *by_key.entry(key).or_insert_with(|| {
            rows.push(DriveForecast {
                label: volume.as_ref().map_or(shown, |v| v.label.clone()),
                free: volume.map(|v| v.free),
                needed: 0,
                unknown: Vec::new(),
            });
            rows.len() - 1
        })
    };
    row_of(&mut rows, save_dir);
    for need in needs {
        let at = row_of(&mut rows, &need.dir);
        match need.remaining.bytes() {
            Some(bytes) => rows[at].needed = rows[at].needed.saturating_add(bytes),
            None => rows[at].unknown.push(need.name.clone()),
        }
    }
    rows
}

/// The drive or share a Windows path is on. Elsewhere a path does not say,
/// so it is the folder itself.
fn drive_name(dir: &Path) -> String {
    match dir.components().next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str().to_string_lossy().into_owned(),
        _ => dir.display().to_string(),
    }
}

/// `path`, or the nearest folder above it that exists.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

/// The drive holding `path`. `None` when it cannot be read.
pub fn volume(path: &Path) -> Option<Volume> {
    let (key, label) = drive_of(existing(path)?)?;
    let free = crate::quiet::free_bytes(path)?;
    Some(Volume { key, label, free })
}

#[cfg(unix)]
fn drive_of(path: &Path) -> Option<(String, String)> {
    use std::os::unix::fs::MetadataExt;
    let path = path.canonicalize().ok()?;
    let device = |p: &Path| p.metadata().ok().map(|m| m.dev());
    let id = device(&path)?;
    let root = path
        .ancestors()
        .take_while(|p| device(p) == Some(id))
        .last()?;
    let label = if root == Path::new("/") {
        "Main drive".to_owned()
    } else {
        root.display().to_string()
    };
    Some((id.to_string(), label))
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(windows)]
fn drive_of(path: &Path) -> Option<(String, String)> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let path = wide(path);
    let mut root = vec![0u16; path.len().max(260)];
    // SAFETY: `path` is NUL-terminated and `root` is as long as stated.
    let ok = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return None;
    }
    let end = root.iter().position(|c| *c == 0)?;
    let root = String::from_utf16_lossy(&root[..end]);
    let label = root.trim_end_matches('\\').to_owned();
    Some((root.to_lowercase(), label))
}

/// Bytes a file takes up on disk; 0 when there is none.
#[cfg(unix)]
pub fn allocated(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    // `blocks` counts 512-byte units whatever the block size of the drive is.
    path.metadata().map_or(0, |m| m.blocks() * 512)
}

#[cfg(windows)]
pub fn allocated(path: &Path) -> u64 {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError, NO_ERROR};
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
    let path = wide(path);
    let mut high = 0u32;
    // SAFETY: `path` is NUL-terminated and `high` is a valid out-pointer.
    let (low, error) = unsafe {
        SetLastError(NO_ERROR);
        let low = GetCompressedFileSizeW(path.as_ptr(), &mut high);
        (low, GetLastError())
    };
    if low == INVALID_FILE_SIZE && error != NO_ERROR {
        return 0;
    }
    u64::from(high) << 32 | u64::from(low)
}
