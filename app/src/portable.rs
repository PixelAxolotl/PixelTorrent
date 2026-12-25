//! Portable mode: settings and resume data in a folder beside the program.
//!
//! It is on while the file `portable.txt` lies beside the program. The normal
//! profile is copied, never moved or changed.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const MARKER: &str = "portable.txt";
pub const DATA_FOLDER: &str = "PixelTorrentData";
/// In the marker: copy the normal profile at the next start.
const COPY: &str = "copy";
/// Belong to the running copy or can be made again.
const NOT_COPIED: &[&str] = &[
    "instance.lock",
    "instance.port",
    "instance.token",
    "logs",
    "screenshots",
];

#[derive(Debug)]
pub enum PortableError {
    /// The folder of the program cannot be written to.
    NotWritable(PathBuf, io::Error),
    Io(PathBuf, io::Error),
}

impl fmt::Display for PortableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotWritable(dir, e) => {
                write!(f, "cannot write to {}: {e}", dir.display())
            }
            Self::Io(path, e) => write!(f, "cannot use {}: {e}", path.display()),
        }
    }
}

impl std::error::Error for PortableError {}

/// The folder that holds the program: of the AppImage or the .app bundle when
/// it runs from one.
pub fn program_dir() -> Option<PathBuf> {
    let exe = match std::env::var_os("APPIMAGE") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe().ok()?,
    };
    if cfg!(target_os = "macos") {
        let bundle = exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"));
        if let Some(bundle) = bundle {
            return bundle.parent().map(Path::to_path_buf);
        }
    }
    exe.parent().map(Path::to_path_buf)
}

pub fn is_enabled(program: &Path) -> bool {
    program.join(MARKER).is_file()
}

fn check_writable(dir: &Path) -> Result<(), PortableError> {
    let probe = dir.join(format!(".pixeltorrent-{}.tmp", std::process::id()));
    fs::File::create_new(&probe)
        .and_then(|_| fs::remove_file(&probe))
        .map_err(|e| PortableError::NotWritable(dir.to_path_buf(), e))
}

/// Turn it on from the next start, with a copy of the profile in use.
pub fn enable(program: &Path) -> Result<(), PortableError> {
    check_writable(program)?;
    let marker = program.join(MARKER);
    fs::write(&marker, COPY).map_err(|e| PortableError::Io(marker, e))
}

/// Turn it off from the next start. The portable folder stays.
pub fn disable(program: &Path) -> Result<(), PortableError> {
    let marker = program.join(MARKER);
    match fs::remove_file(&marker) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(PortableError::Io(marker, e)),
        _ => Ok(()),
    }
}

/// The data folder for this start. While a copy of the app still runs on the
/// profile that is being left, a new launch goes to that copy.
pub fn choose(program: &Path, normal: &Path, now: u64) -> Result<PathBuf, PortableError> {
    let data = program.join(DATA_FOLDER);
    if !is_enabled(program) {
        let running = data.is_dir() && crate::instance::is_running(&data);
        return Ok(if running { data } else { normal.to_path_buf() });
    }
    let copy_waits = fs::read_to_string(program.join(MARKER)).is_ok_and(|text| text.trim() == COPY);
    if copy_waits && crate::instance::is_running(normal) {
        return Ok(normal.to_path_buf());
    }
    prepare(program, normal, now)
}

/// The data folder for this start, made ready. `normal` is the usual profile.
pub fn prepare(program: &Path, normal: &Path, now: u64) -> Result<PathBuf, PortableError> {
    check_writable(program)?;
    let data = program.join(DATA_FOLDER);
    let marker = program.join(MARKER);
    let copy = fs::read_to_string(&marker).is_ok_and(|text| text.trim() == COPY);
    let io_at = |path: &Path| {
        let path = path.to_path_buf();
        move |e| PortableError::Io(path, e)
    };
    if copy {
        if normal.is_dir() {
            // Copied whole before it gets the name, so a stop leaves no half profile.
            let staged = program.join(format!("{DATA_FOLDER}.new"));
            if staged.exists() {
                fs::remove_dir_all(&staged).map_err(io_at(&staged))?;
            }
            copy_dir(normal, &staged, NOT_COPIED).map_err(io_at(&staged))?;
            if data.exists() {
                let old = program.join(format!("{DATA_FOLDER}.old-{now}"));
                fs::rename(&data, &old).map_err(io_at(&data))?;
            }
            fs::rename(&staged, &data).map_err(io_at(&data))?;
        }
        fs::write(&marker, "").map_err(io_at(&marker))?;
    }
    fs::create_dir_all(&data).map_err(io_at(&data))?;
    check_writable(&data)?;
    Ok(data)
}

fn copy_dir(from: &Path, to: &Path, skip: &[&str]) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip.iter().any(|s| name == *s) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &to.join(&name), &[])?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}
