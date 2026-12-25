//! The folders of the tidy library, and the rule that keeps them apart from
//! everything torrents use: a library folder is never the same as, inside or
//! around a download, move or torrent folder. So no move, repair or delete of a
//! torrent can reach a library file by its path.
//!
//! The list is a small file of its own, not part of the settings or a backup:
//! restoring those must not make a folder of the library look free.

use crate::engine::{content_dir, paths_overlap, target_key_raw, Backend, Engine};
use crate::guarded_storage::folder_id;
use crate::reattach::{plain, resolve};
use crate::store::{EpisodeHistoryEntry, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long the drives may take to say where folders are. Callers hold the
/// engine lock.
const LIMIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub path: String,
    /// Where it was with every link followed, when it was chosen.
    real: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryFolders {
    pub enabled: bool,
    pub current: Option<Folder>,
    /// Something was put in the current folder.
    pub used: bool,
    /// Library folders of before that had something put in them.
    pub former: Vec<Folder>,
    /// Copy episodes instead of giving the torrent's file a second name.
    pub copy: bool,
    /// Finished torrents whose episodes are still to be added. Saved, so that
    /// neither a restart nor a folder that is away for a while loses them.
    pub pending: BTreeSet<String>,
}

/// A folder as the disk has it.
struct Real {
    key: String,
    /// Identity of the folder itself, then of every one above it: two names of
    /// one place (a drive letter and a share, a bind mount) are told by this.
    ids: Vec<Option<(u64, u64)>>,
}

impl Real {
    fn of(path: &Path) -> io::Result<Self> {
        let path = resolve(path)?;
        let ids = path.ancestors().map(|p| folder_id(p).ok().flatten());
        Ok(Self {
            key: key(&path),
            ids: ids.collect(),
        })
    }

    fn overlaps(&self, other: &Self) -> bool {
        let within = |outer: &Self, inner: &Self| {
            let id = outer.ids.first().copied().flatten();
            id.is_some() && inner.ids.contains(&id)
        };
        paths_overlap(&self.key, &other.key) || within(self, other) || within(other, self)
    }
}

fn key(path: &Path) -> String {
    target_key_raw(&path.to_string_lossy())
}

/// The answer of `ask`, which reads the disk, if it comes in time.
fn in_time<T: Send + 'static>(
    ask: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || tell.send(ask()))
        .map_err(|e| format!("cannot look up the library folder: {e}"))?;
    told.recv_timeout(LIMIT).unwrap_or_else(|_| {
        Err("a drive does not answer, so it cannot be told whether the folder is apart from the library; try again later".to_owned())
    })
}

fn is_empty_folder(path: &str) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

impl LibraryFolders {
    /// Strict: no older copy is taken instead, as that may miss a folder.
    pub fn load(store: &Store) -> Result<Self, String> {
        store.load_library_folders().map_err(|e| {
            format!(
                "the list of library folders cannot be read ({e}); save the library folder again in Settings > Automation"
            )
        })
    }

    pub fn all(&self) -> impl Iterator<Item = &Folder> {
        self.current.iter().chain(&self.former)
    }

    /// The library folder that `dir` overlaps, by name only: no disk is read.
    pub(crate) fn named_like(&self, dir: &Path) -> Option<&Folder> {
        let dir = key(dir);
        self.all().find(|f| {
            [&f.path, &f.real]
                .iter()
                .any(|p| paths_overlap(&key(p.as_ref()), &dir))
        })
    }

    /// Whether the file at a path from `fs::canonicalize` is in a library
    /// folder. Asks the disk once where those are now; a drive that does not
    /// answer leaves where they were when they were chosen.
    pub(crate) fn has_file(&self) -> impl Fn(&Path) -> bool {
        let paths: Vec<PathBuf> = self.all().map(|f| (&f.path).into()).collect();
        let now = match paths.is_empty() {
            true => Vec::new(),
            false => {
                let look = move || Ok(paths.iter().flat_map(|p| resolve(p)).collect());
                in_time(look).unwrap_or_default()
            }
        };
        let then = self.all().map(|f| PathBuf::from(&f.real));
        let folders: Vec<String> = now.into_iter().chain(then).map(|p| key(&p)).collect();
        move |real| {
            let real = key(&plain(real.to_path_buf()));
            folders.iter().any(|f| Path::new(&real).starts_with(f))
        }
    }

    /// Those of the folders that overlap one of `dirs`, or hold one of the
    /// `files` that links in `dirs` lead to. Blocks on the disk.
    fn touched(&self, dirs: &[PathBuf], files: &[PathBuf]) -> Result<Vec<Folder>, String> {
        let look = |path: &Path| {
            Real::of(path).map_err(|e| format!("cannot tell where {} is: {e}", path.display()))
        };
        let wanted: Vec<Real> = dirs.iter().map(|d| look(d)).collect::<Result<_, _>>()?;
        let mut linked = Vec::new();
        for file in files {
            let real = resolve(file)
                .map_err(|e| format!("cannot tell where {} is: {e}", file.display()))?;
            let real = key(&real);
            if !wanted.iter().any(|d| Path::new(&real).starts_with(&d.key)) {
                linked.push(real);
            }
        }
        let touched = self.all().filter(|f| {
            // A library drive that is not there now is still kept apart by name.
            let now = Real::of(f.path.as_ref()).ok();
            let then = Real {
                key: key(f.real.as_ref()),
                ids: Vec::new(),
            };
            now.into_iter().chain([then]).any(|f| {
                wanted.iter().any(|dir| f.overlaps(dir))
                    || linked.iter().any(|file| paths_overlap(&f.key, file))
            })
        });
        Ok(touched.cloned().collect())
    }
}

/// Refuse `dirs` for torrents when a library folder is the same as, in or around
/// one of them, now or by a link; `files` are those a torrent has in there. An
/// emptied former library folder is free again. Call with the engine lock held,
/// so that no library folder is chosen meanwhile.
pub fn refuse(store: &Store, dirs: &[PathBuf], files: &[PathBuf]) -> Result<(), String> {
    let folders = LibraryFolders::load(store)?;
    if folders.all().next().is_none() {
        return Ok(());
    }
    let (ask, dirs, files) = (folders.clone(), dirs.to_vec(), files.to_vec());
    let free = in_time(move || {
        let touched = ask.touched(&dirs, &files)?;
        let taken = |f: &&Folder| ask.current.as_ref() == Some(*f) || !is_empty_folder(&f.path);
        if let Some(folder) = touched.iter().find(taken) {
            let (is, hint) = if ask.current.as_ref() == Some(folder) {
                ("is", "")
            } else {
                ("was", " (or empty that one first)")
            };
            return Err(format!(
                "{} {is} a library folder, and torrents may not use a folder that is the same, in it or around it; choose another folder{hint}",
                folder.path
            ));
        }
        Ok(touched)
    })?;
    if free.is_empty() {
        return Ok(());
    }
    let _changing = changing();
    let mut folders = LibraryFolders::load(store)?;
    folders.former.retain(|f| !free.contains(f));
    save(store, &folders)
}

/// Note finished torrents for the library; nothing while it is off.
pub fn queue<'a>(store: &Store, ids: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    let _changing = changing();
    let mut folders = LibraryFolders::load(store)?;
    if !folders.enabled {
        return Ok(());
    }
    let before = folders.pending.len();
    folders.pending.extend(ids.into_iter().map(str::to_owned));
    match folders.pending.len() == before {
        true => Ok(()),
        false => save(store, &folders),
    }
}

/// The torrent is dealt with.
pub(crate) fn unqueue(store: &Store, id: &str) -> Result<(), String> {
    let _changing = changing();
    let mut folders = LibraryFolders::load(store)?;
    match folders.pending.remove(id) {
        true => save(store, &folders),
        false => Ok(()),
    }
}

/// Whether episodes are copied from now on. What is in the library stays as it is.
pub fn set_copy(store: &Store, copy: bool) -> Result<(), String> {
    let _changing = changing();
    let mut folders = LibraryFolders::load(store)?;
    match folders.copy == copy {
        true => Ok(()),
        false => {
            folders.copy = copy;
            save(store, &folders)
        }
    }
}

fn save(store: &Store, folders: &LibraryFolders) -> Result<(), String> {
    store
        .save_library_folders(folders)
        .map_err(|e| format!("the list of library folders cannot be saved: {e}"))
}

/// Held from reading the list to saving it: the window and the thread that adds
/// episodes both change it.
fn changing() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before the first file goes into the current folder: from here on it stays on
/// the list, also when another one is chosen.
pub(crate) fn mark_used(store: &Store, folder: &Folder) -> Result<(), String> {
    let _changing = changing();
    let mut folders = LibraryFolders::load(store)?;
    if !folders.enabled || folders.current.as_ref() != Some(folder) {
        return Err("the library folder was changed just now".to_owned());
    }
    if folders.used {
        return Ok(());
    }
    folders.used = true;
    save(store, &folders)
}

/// Every folder torrents use now or used before. The second list is of those
/// that matter only while they are still there.
fn torrent_folders<B: Backend>(
    engine: &Engine<B>,
    store: &Store,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), StoreError> {
    let mut now = engine.torrent_dirs();
    let mut add = |dir: &str| {
        if !dir.trim().is_empty() {
            now.push(dir.trim().into());
        }
    };
    add(&store.load_settings()?.save_path);
    add(&store.load_automation()?.move_dir);
    store.load_rules()?.iter().for_each(|r| add(&r.rule_dir));
    store.load_feeds()?.iter().for_each(|f| add(&f.rule_dir));
    store.load_series()?.iter().for_each(|s| add(&s.folder));
    let mut before: Vec<PathBuf> = Vec::new();
    for id in store.list_kept() {
        let kept = store.load_kept(&id).unwrap_or_default();
        let Ok(kept) = serde_json::from_slice::<serde_json::Value>(&kept) else {
            continue;
        };
        let text = |name: &str| kept.get(name).and_then(|v| v.as_str()).unwrap_or_default();
        if !text("output_dir").is_empty() {
            before.push(content_dir(text("output_dir"), text("folder")).into());
        }
    }
    match store.episode_history_load().entry {
        EpisodeHistoryEntry::Loaded(history) => {
            let places = history.records.into_iter().filter_map(|r| r.location);
            before.extend(places.filter(|p| !p.is_empty()).map(PathBuf::from));
        }
        EpisodeHistoryEntry::Missing => {}
        EpisodeHistoryEntry::Unreadable(e) => return Err(e),
    }
    before.sort_unstable();
    before.dedup();
    Ok((now, before))
}

/// Turn the library on or off and set its folder. Refuses a folder that is not
/// apart from those of the torrents.
pub fn choose<B: Backend>(
    engine: &Engine<B>,
    store: &Store,
    enabled: bool,
    dir: &str,
) -> Result<LibraryFolders, String> {
    let dir = dir.trim();
    let _changing = changing();
    let mut folders = match store.load_library_folders() {
        Ok(folders) => folders,
        // Saving a folder is how the user repairs a damaged list.
        Err(StoreError::Corrupt { .. }) if !dir.is_empty() => {
            store
                .put_library_folders_aside()
                .map_err(|e| format!("the damaged list of library folders cannot be moved: {e}"))?;
            LibraryFolders::default()
        }
        Err(e) => return Err(format!("the list of library folders cannot be read: {e}")),
    };
    if enabled && dir.is_empty() {
        return Err("choose a library folder".to_owned());
    }
    let same = folders.current.as_ref().map_or("", |f| &f.path) == dir;
    if same && folders.enabled == enabled {
        return Ok(folders);
    }
    // Turning it off needs no look at the disk.
    let new = if same && !enabled {
        folders.current.clone()
    } else if dir.is_empty() {
        None
    } else {
        // A move that runs may be on its way to that folder.
        let _no_move = crate::relocation::try_move_guard()
            .ok_or("files are being moved; try again when that is finished")?;
        let (now, before) = torrent_folders(engine, store)
            .map_err(|e| format!("cannot tell which folders torrents use: {e}"))?;
        let path = PathBuf::from(dir);
        Some(in_time(move || check_apart(&path, now, before))?)
    };
    let old = std::mem::replace(&mut folders.current, new);
    if folders.current != old {
        let used = std::mem::take(&mut folders.used);
        folders.former.extend(old.filter(|_| used));
    }
    if let Some(current) = &folders.current {
        // It was the library before, so what is in it may be from this app.
        let before = folders.former.len();
        folders.former.retain(|f| f.real != current.real);
        folders.used |= folders.former.len() != before;
    }
    folders.enabled = enabled;
    // Turning it on again adds all that is finished.
    if !enabled {
        folders.pending.clear();
    }
    save(store, &folders)?;
    Ok(folders)
}

fn check_apart(dir: &Path, now: Vec<PathBuf>, before: Vec<PathBuf>) -> Result<Folder, String> {
    if !dir.is_absolute() || !dir.is_dir() {
        return Err(format!("library folder not found: {}", dir.display()));
    }
    let failed = |dir: &Path, e: io::Error| format!("cannot tell where {} is: {e}", dir.display());
    let real = resolve(dir).map_err(|e| failed(dir, e))?;
    let library = Real::of(dir).map_err(|e| failed(dir, e))?;
    let before = before
        .into_iter()
        .filter(|d| !matches!(d.try_exists(), Ok(false)));
    for used in now.into_iter().chain(before) {
        if Real::of(&used)
            .map_err(|e| failed(&used, e))?
            .overlaps(&library)
        {
            return Err(format!(
                "torrents use {}, and the library needs a folder of its own: not the same, not in it and not around it. Choose another folder",
                used.display()
            ));
        }
    }
    Ok(Folder {
        path: dir.to_string_lossy().into_owned(),
        real: real.to_string_lossy().into_owned(),
    })
}
