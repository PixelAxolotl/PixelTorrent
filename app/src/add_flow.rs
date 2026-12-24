//! The Add window's staged state and its final confirmation, outside the
//! window code so tests can run the real locking.

use crate::commands::{self, CmdError, StagedAdd};
use crate::engine::{AddOptions, Engine};
use crate::lockcheck::{self, Lock};
use crate::peersession::{ListedFile, PeerSession, Source};
use crate::store::{ContentLayout, Store};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Destination and start choices read from the Add window at confirm time.
pub struct AddDestination {
    pub dir: String,
    pub paused: bool,
    pub layout: ContentLayout,
}

pub enum FileDialogKind {
    NewFile {
        bytes: Vec<u8>,
        id: String,
        dir: String,
        paused: bool,
    },
    NewMagnet {
        id: String,
        link: String,
        dir: String,
        paused: bool,
        tries: u8,
        /// Which staging this is, from `next_generation`: file lists asked
        /// for by another one are dropped.
        generation: u64,
    },
    Edit {
        id: String,
    },
}

pub struct FileDialogState {
    pub kind: FileDialogKind,
    pub files: Vec<ListedFile>,
    pub checked: Vec<bool>,
    // Per-file download class: 2 = high (first), 1 = normal, 0 = low (last).
    pub priority: Vec<u8>,
    pub fetching: bool,
}

pub fn next_generation() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// What a resolved file list did to the Add window.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    Ignored,
    Listed,
    /// The last try failed for this link; Add downloads everything.
    GaveUp(String),
}

/// Hand a resolve result to the staged magnet that asked for it.
pub fn apply_resolved(
    staged: Option<&mut FileDialogState>,
    generation: u64,
    result: Result<Vec<ListedFile>, String>,
    warn_risky: bool,
) -> Resolved {
    let Some(state) = staged.filter(|s| s.fetching) else {
        return Resolved::Ignored;
    };
    let FileDialogKind::NewMagnet {
        link,
        tries,
        generation: current,
        ..
    } = &state.kind
    else {
        return Resolved::Ignored;
    };
    if *current != generation {
        return Resolved::Ignored;
    }
    match result {
        Ok(files) if !files.is_empty() => {
            state.checked = crate::quiet::default_checked(&files, warn_risky);
            state.priority = vec![1; files.len()];
            state.files = files;
            state.fetching = false;
            Resolved::Listed
        }
        _ if *tries >= 8 => {
            let link = link.clone();
            state.fetching = false;
            Resolved::GaveUp(link)
        }
        _ => Resolved::Ignored,
    }
}

fn refused(message: impl Into<String>) -> CmdError {
    CmdError::new("add", message)
}

/// Something else, such as a feed, may have added it since it was staged.
/// Said before its remembered source is replaced.
fn refuse_listed(engine: &Engine<PeerSession>, id: &str) -> Result<(), CmdError> {
    if engine.has_job(id) {
        return Err(refused("already in list"));
    }
    Ok(())
}

/// Add a single-file .torrent that `stage_torrent` let through.
pub fn add_single(
    engine: &Mutex<Engine<PeerSession>>,
    id: &str,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<(), CmdError> {
    let mut engine = lockcheck::lock(Lock::Engine, engine);
    refuse_listed(&engine, id)?;
    let source = Source::TorrentBytes {
        bytes: bytes.to_vec(),
    };
    engine.backend().remember_source(id, source);
    let opts = AddOptions {
        paused: dest.paused,
        layout: dest.layout,
        ..Default::default()
    };
    commands::commit_torrent_bytes_with(&mut engine, bytes, &dest.dir, opts)?;
    Ok(())
}

/// What confirming a .torrent did.
#[derive(Debug, PartialEq, Eq)]
pub enum Confirmed {
    /// Staged until its files are chosen.
    PickFiles,
    Added,
}

/// First confirmation of a .torrent. It takes every lock it needs itself, so the
/// caller holds none: a guard held around this call froze the app.
pub fn confirm_torrent(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<Confirmed, CmdError> {
    match stage_torrent(engine, store, files, bytes, dest)? {
        StagedAdd::PickFiles { .. } => Ok(Confirmed::PickFiles),
        StagedAdd::Single { id } => {
            add_single(engine, &id, bytes, dest)?;
            Ok(Confirmed::Added)
        }
    }
}

/// A multi-file .torrent is staged; a single-file one comes back to be added.
fn stage_torrent(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    bytes: &[u8],
    dest: &AddDestination,
) -> Result<StagedAdd, CmdError> {
    let engine = lockcheck::lock(Lock::Engine, engine);
    let store = lockcheck::lock(Lock::Store, store);
    let staged = commands::stage_torrent_bytes(&engine, bytes)?;
    if let StagedAdd::PickFiles { id, files: listed } = &staged {
        let warn = store
            .load_settings()
            .map(|s| s.quiet.warn_suspicious)
            .unwrap_or(true);
        *lockcheck::lock(Lock::Files, files) = Some(FileDialogState {
            kind: FileDialogKind::NewFile {
                bytes: bytes.to_vec(),
                id: id.clone(),
                dir: dest.dir.clone(),
                paused: dest.paused,
            },
            checked: crate::quiet::default_checked(listed, warn),
            priority: vec![1; listed.len()],
            files: listed.clone(),
            fetching: false,
        });
    }
    Ok(staged)
}

/// Add what is staged. `page` is the open Add window as it reads now; without it
/// the choices made at staging apply. `Some(folder)` once the job is added; on
/// an error everything stays staged for another try.
pub fn commit_staged(
    engine: &Mutex<Engine<PeerSession>>,
    store: &Mutex<Store>,
    files: &Mutex<Option<FileDialogState>>,
    page: Option<AddDestination>,
) -> Result<Option<String>, CmdError> {
    let mut engine = lockcheck::lock(Lock::Engine, engine);
    let store = lockcheck::lock(Lock::Store, store);
    let mut staged = lockcheck::lock(Lock::Files, files);
    let Some(state) = staged.as_ref() else {
        return Ok(None);
    };
    let (id, source, dir, paused) = match &state.kind {
        FileDialogKind::NewFile {
            bytes,
            id,
            dir,
            paused,
        } => {
            let bytes = bytes.clone();
            (id, Source::TorrentBytes { bytes }, dir, *paused)
        }
        FileDialogKind::NewMagnet {
            id,
            link,
            dir,
            paused,
            ..
        } => {
            let link = link.clone();
            (id, Source::Magnet { link }, dir, *paused)
        }
        FileDialogKind::Edit { .. } => return Ok(None),
    };
    if state.fetching {
        return Err(refused("still fetching file list…"));
    }
    let dest = page.unwrap_or_else(|| AddDestination {
        dir: dir.clone(),
        paused,
        layout: commands::default_layout(&store),
    });
    refuse_listed(&engine, id)?;
    if dest.dir.trim().is_empty() {
        return Err(refused("download folder must be non-empty"));
    }
    std::fs::create_dir_all(&dest.dir)
        .map_err(|e| refused(format!("cannot create folder: {e}")))?;
    let mut opts =
        commands::staged_add_options(&state.files, &state.checked, &state.priority, dest.paused);
    opts.layout = dest.layout;
    engine.backend().remember_source(id, source.clone());
    match source {
        Source::TorrentBytes { bytes } => {
            commands::commit_torrent_bytes_with(&mut engine, &bytes, &dest.dir, opts)?
        }
        Source::Magnet { link } => commands::add_magnet_with(&mut engine, &link, &dest.dir, opts)?,
    };
    *staged = None;
    Ok(Some(dest.dir))
}
