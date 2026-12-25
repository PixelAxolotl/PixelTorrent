//! Storage for opening a torrent over files the user already has.
//!
//! The caller states what it found at every path. A file that must be kept is
//! opened read-only, a proven unfinished one read-write without truncating,
//! and only paths that were empty are created. Nothing is resized or deleted.

use crate::file_marks::LiveMarks;
use crate::own_files::OwnFile;
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::SystemTime;

use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

/// Which file (volume and index, device and inode) a handle is open on; `None`
/// where the file system gives no identity.
pub type FileId = Option<(u64, u64)>;

#[cfg(unix)]
pub fn file_id(file: &File) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.ino() != 0).then(|| (meta.dev(), meta.ino())))
}

/// How many names (hard links) the file has.
#[cfg(unix)]
pub fn links(file: &File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}

#[cfg(windows)]
pub fn links(file: &File) -> io::Result<u64> {
    Ok(handle_info(file)?.nNumberOfLinks.into())
}

#[cfg(windows)]
fn handle_info(
    file: &File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    // SAFETY: a plain C struct, filled in by the call on a handle that is open.
    let mut info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(windows)]
pub fn file_id(file: &File) -> io::Result<FileId> {
    let info = handle_info(file)?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((index != 0).then(|| (u64::from(info.dwVolumeSerialNumber), index)))
}

/// Identity of a folder; `None` also when there is none.
pub fn folder_id(path: &Path) -> io::Result<FileId> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS: required to open a folder.
        options.custom_flags(0x0200_0000);
    }
    match options.open(path) {
        Ok(folder) => file_id(&folder),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Which file is at a path, and how it was then.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    pub id: FileId,
    pub len: u64,
    pub mtime: SystemTime,
    /// Last change of any kind; putting the file there by a rename counts.
    pub changed: SystemTime,
}

impl Stamp {
    /// Blocks on the disk. A link is not followed on Unix.
    #[cfg(unix)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path)?;
        let changed = unix_time(meta.ctime(), meta.ctime_nsec());
        Ok(Self {
            id: (meta.ino() != 0).then(|| (meta.dev(), meta.ino())),
            len: meta.len(),
            mtime: meta.modified()?,
            changed: changed.ok_or(io::ErrorKind::InvalidData)?,
        })
    }

    #[cfg(windows)]
    pub fn of(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_READ_ATTRIBUTES,
        };
        // Also works while another program has the file open for itself.
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .open(path)?;
        let meta = file.metadata()?;
        // SAFETY: a plain C struct, filled in by the call on a handle that is open.
        let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
        let handle = file.as_raw_handle() as _;
        let out = std::ptr::from_mut(&mut info).cast();
        if unsafe { GetFileInformationByHandleEx(handle, FileBasicInfo, out, size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // 100 ns steps from 1601 to 1970. FAT and exFAT have no change time.
        const UNIX_START: i64 = 116_444_736_000_000_000;
        let changed = match u64::try_from(info.ChangeTime - UNIX_START) {
            Ok(steps) => SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(steps * 100),
            Err(_) => meta.modified()?.max(meta.created()?),
        };
        Ok(Self {
            id: file_id(&file)?,
            len: meta.len(),
            mtime: meta.modified()?,
            changed,
        })
    }

    pub fn still_at(&self, path: &Path) -> bool {
        self.still(|| Self::of(path))
    }

    fn still(&self, look: impl Fn() -> io::Result<Self>) -> bool {
        let like = |now: &Self| (self.len, self.mtime) == (now.len, now.mtime);
        let Some(now) = look().ok().filter(like) else {
            return false;
        };
        // Some network drives number a file anew at every look.
        now.id == self.id || look().is_ok_and(|again| again.id != now.id && like(&again))
    }
}

/// `nanos` count up from `secs`, also before 1970.
#[cfg(any(unix, test))]
fn unix_time(secs: i64, nanos: i64) -> Option<SystemTime> {
    let whole = std::time::Duration::from_secs(secs.unsigned_abs());
    let time = match secs < 0 {
        true => SystemTime::UNIX_EPOCH.checked_sub(whole),
        false => SystemTime::UNIX_EPOCH.checked_add(whole),
    };
    time?.checked_add(std::time::Duration::from_nanos(nanos.try_into().ok()?))
}

/// What the caller saw at one file of the torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Padding,
    Absent,
    /// Absent and not ticked: created only when a piece it shares is written.
    Unwanted,
    Protected {
        len: u64,
        mtime: SystemTime,
        id: FileId,
    },
    Writable {
        len: u64,
        mtime: SystemTime,
        id: FileId,
    },
}

/// A guarded open was turned down; nothing on disk was changed.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The regular file at `root/relative`, or `None` when nothing is there.
/// Links at the file or at a folder below `root` are refused.
pub(crate) fn entry(root: &Path, relative: &Path) -> Result<Option<Metadata>, String> {
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("is not a plain relative path".to_owned());
    }
    let mut path = root.to_path_buf();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot be read ({e})")),
        };
        // True for Windows junctions as well as symlinks.
        if meta.file_type().is_symlink() {
            return Err("is or goes through a link".to_owned());
        }
        if parts.peek().is_some() {
            if !meta.is_dir() {
                return Err("has a file where a folder is expected".to_owned());
            }
        } else if !meta.is_file() {
            return Err("is a folder or another special entry".to_owned());
        } else {
            return Ok(Some(meta));
        }
    }
    Err("has no file name".to_owned())
}

/// What is at one file of the torrent now, for an open that follows at once.
pub(crate) fn expect_now(root: &Path, relative: &Path, keep: bool) -> Result<Expect, String> {
    if entry(root, relative)?.is_none() {
        return Ok(Expect::Absent);
    }
    let look = || -> io::Result<Expect> {
        let file = File::open(root.join(relative))?;
        let meta = file.metadata()?;
        let (len, mtime, id) = (meta.len(), meta.modified()?, file_id(&file)?);
        Ok(if keep {
            Expect::Protected { len, mtime, id }
        } else {
            Expect::Writable { len, mtime, id }
        })
    };
    look().map_err(|e| format!("cannot be read ({e})"))
}

fn unchanged(meta: &Metadata, len: u64, mtime: SystemTime) -> bool {
    meta.len() == len && meta.modified().is_ok_and(|m| m == mtime)
}

#[cfg(unix)]
pub(crate) fn read_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
pub(crate) fn read_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn write_at(file: &File, offset: u64, buf: &[u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
pub(crate) fn write_at(file: &File, mut offset: u64, mut buf: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        offset += n as u64;
        buf = &buf[n..];
    }
    Ok(())
}

struct Slot {
    /// Empty for padding, and for an unwanted file nothing was written to.
    file: OnceLock<OwnFile>,
    writable: bool,
    /// Held while an unwanted file is created.
    unwanted: Option<(PathBuf, Mutex<()>)>,
}

#[derive(Clone)]
pub struct GuardedStorageFactory {
    root: Arc<PathBuf>,
    root_id: FileId,
    plan: Arc<Vec<Expect>>,
    /// A saved have-list for another place, dropped once the plan is accepted.
    stale: Option<Arc<PathBuf>>,
    /// The handles of the first successful open; later opens reuse them, so a
    /// path is never looked up a second time.
    opened: Arc<Mutex<Option<Arc<Vec<Slot>>>>>,
    /// Empty files and folders made so far; never deleted on the way back, as
    /// that could hit something that is not ours.
    created: Arc<Mutex<Vec<PathBuf>>>,
    differing: Differing,
    marks: Option<Arc<LiveMarks>>,
}

/// Kept files that were given other bytes than they have, and in which piece.
pub(crate) type Differing = Arc<Mutex<BTreeSet<(usize, u64)>>>;

impl GuardedStorageFactory {
    pub fn new(root: PathBuf, root_id: FileId, plan: Vec<Expect>, stale: Option<PathBuf>) -> Self {
        Self {
            root: Arc::new(root),
            root_id,
            plan: Arc::new(plan),
            stale: stale.map(Arc::new),
            opened: Arc::default(),
            created: Arc::default(),
            differing: Arc::default(),
            marks: None,
        }
    }

    pub(crate) fn with_marks(self, marks: Arc<LiveMarks>) -> Self {
        let marks = Some(marks);
        Self { marks, ..self }
    }

    fn own(&self, file: File, relative: &Path, index: usize) -> OwnFile {
        let marks = self.marks.clone().map(|marks| (marks, index));
        OwnFile::new(file, self.root.join(relative), marks)
    }

    pub(crate) fn differing(&self) -> Differing {
        self.differing.clone()
    }

    /// librqbit opens the files and registers the torrent in one step, so this
    /// also says that the add using this factory is the one in the session.
    pub(crate) fn opened(&self) -> bool {
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        opened.is_some()
    }

    pub(crate) fn created(&self) -> Vec<PathBuf> {
        let created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        created.clone()
    }

    /// Every path still is what the plan says. Touches nothing.
    fn compare(&self, files: &[(PathBuf, bool)]) -> Result<(), Refused> {
        if files.len() != self.plan.len() {
            return Err(Refused("the file list does not match".to_owned()));
        }
        if self.root_id.is_some() && folder_id(&self.root).ok().flatten() != self.root_id {
            return Err(Refused(
                "the folder changed since it was checked".to_owned(),
            ));
        }
        // Two names of one file: writing through one would change the other.
        let mut seen: HashMap<(u64, u64), (usize, bool)> = HashMap::new();
        for (i, expect) in self.plan.iter().enumerate() {
            let (id, kept) = match *expect {
                Expect::Protected { id, .. } => (id, true),
                Expect::Writable { id, .. } => (id, false),
                Expect::Padding | Expect::Absent | Expect::Unwanted => continue,
            };
            let Some(id) = id else { continue };
            if let Some((first, first_kept)) = seen.insert(id, (i, kept)) {
                if !kept || !first_kept {
                    return Err(Refused(format!(
                        "{} and {} are the same file (a hard link)",
                        files[first].0.display(),
                        files[i].0.display()
                    )));
                }
            }
        }
        for ((relative, padding), expect) in files.iter().zip(self.plan.iter()) {
            let refuse = |why: &str| Refused(format!("{}: {why}", relative.display()));
            if *padding != (*expect == Expect::Padding) {
                return Err(refuse("the file list does not match"));
            }
            if *padding {
                continue;
            }
            let found = entry(&self.root, relative).map_err(|why| refuse(&why))?;
            let same = match (expect, &found) {
                (Expect::Absent | Expect::Unwanted, None) => true,
                (
                    Expect::Protected { len, mtime, .. } | Expect::Writable { len, mtime, .. },
                    Some(meta),
                ) => unchanged(meta, *len, *mtime),
                _ => false,
            };
            if !same {
                return Err(refuse("changed since it was checked"));
            }
        }
        Ok(())
    }

    /// A new file where none is, with the folders on the way.
    fn create(&self, relative: &Path, created: &mut Vec<PathBuf>) -> Result<File, String> {
        let path = self.root.join(relative);
        let io_error = |e: io::Error| format!("cannot be opened ({e})");
        if let Some(parent) = path.parent() {
            let first_missing = parent.ancestors().take_while(|a| !a.exists()).last();
            let first_missing = first_missing.map(Path::to_path_buf);
            std::fs::create_dir_all(parent).map_err(io_error)?;
            created.extend(first_missing);
        }
        if entry(&self.root, relative)?.is_some() {
            return Err("changed since it was checked".to_owned());
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(io_error)?;
        created.push(path);
        Ok(file)
    }

    fn open_one(
        &self,
        index: usize,
        relative: &Path,
        expect: Expect,
        created: &mut Vec<PathBuf>,
    ) -> Result<Slot, String> {
        let path = self.root.join(relative);
        let io_error = |e: io::Error| format!("cannot be opened ({e})");
        let (file, writable) = match expect {
            Expect::Padding | Expect::Unwanted => {
                let unwanted = expect == Expect::Unwanted;
                return Ok(Slot {
                    file: OnceLock::new(),
                    writable: unwanted,
                    unwanted: unwanted.then(|| (relative.to_path_buf(), Mutex::default())),
                });
            }
            Expect::Absent => (self.create(relative, created)?, true),
            Expect::Protected { .. } => (File::open(&path).map_err(io_error)?, false),
            Expect::Writable { .. } => (
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(io_error)?,
                true,
            ),
        };
        if let Expect::Protected { len, mtime, id } | Expect::Writable { len, mtime, id } = expect {
            let handle = file.metadata().map_err(io_error)?;
            // The path again: no link may have appeared on the way.
            let linked = entry(&self.root, relative)?.is_none();
            let other = id.is_some() && file_id(&file).map_err(io_error)? != id;
            if linked || other || !unchanged(&handle, len, mtime) {
                return Err("changed since it was checked".to_owned());
            }
        }
        Ok(Slot {
            file: self.own(file, relative, index).into(),
            writable,
            unwanted: None,
        })
    }

    fn open(&self, files: &[(PathBuf, bool)]) -> Result<Vec<Slot>, Refused> {
        self.compare(files)?;
        let mut created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        let mut slots = Vec::with_capacity(files.len());
        for (index, ((relative, _), expect)) in files.iter().zip(self.plan.iter()).enumerate() {
            match self.open_one(index, relative, *expect, &mut created) {
                Ok(slot) => slots.push(slot),
                Err(why) => return Err(Refused(format!("{}: {why}", relative.display()))),
            }
        }
        if let Some(stale) = &self.stale {
            match std::fs::remove_file(stale.as_path()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(Refused(format!("cannot drop the old piece list ({e})")));
                }
                _ => {}
            }
        }
        Ok(slots)
    }
}

impl StorageFactory for GuardedStorageFactory {
    type Storage = GuardedStorage;

    fn create(
        &self,
        _shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<GuardedStorage> {
        Ok(GuardedStorage {
            factory: self.clone(),
            slots: RwLock::new(None),
            starts: Arc::default(),
            piece_len: 1,
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

pub struct GuardedStorage {
    factory: GuardedStorageFactory,
    slots: RwLock<Option<Arc<Vec<Slot>>>>,
    /// Where each file starts in the torrent.
    starts: Arc<Vec<u64>>,
    piece_len: u64,
}

impl GuardedStorage {
    fn with_file<T>(
        &self,
        file_id: usize,
        run: impl FnOnce(&OwnFile, bool) -> io::Result<T>,
    ) -> anyhow::Result<T> {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        let slot = slots
            .as_ref()
            .and_then(|s| s.get(file_id))
            .ok_or_else(|| anyhow::anyhow!("no such file"))?;
        let file = slot
            .file
            .get()
            .ok_or_else(|| anyhow::anyhow!("there is no file"))?;
        Ok(run(file, slot.writable)?)
    }

    fn create_unwanted(&self, file_id: usize) -> anyhow::Result<()> {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        let slot = slots.as_ref().and_then(|s| s.get(file_id));
        let Some((slot, (relative, making))) = slot.and_then(|s| Some((s, s.unwanted.as_ref()?)))
        else {
            return Ok(());
        };
        let _making = making.lock().unwrap_or_else(|e| e.into_inner());
        if slot.file.get().is_none() {
            let file = self.factory.create(relative, &mut Vec::new());
            let file = file.map_err(|why| anyhow::anyhow!("{}: {why}", relative.display()))?;
            let _ = slot.file.set(self.factory.own(file, relative, file_id));
        }
        Ok(())
    }
}

impl TorrentStorage for GuardedStorage {
    fn init(
        &mut self,
        _shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let starts = metadata.file_infos.iter().map(|f| f.offset_in_torrent);
        self.starts = Arc::new(starts.collect());
        self.piece_len = metadata.info.lengths().default_piece_length().into();
        let mut opened = self
            .factory
            .opened
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if opened.is_none() {
            let files: Vec<(PathBuf, bool)> = metadata
                .file_infos
                .iter()
                .map(|f| (f.relative_filename.clone(), f.attrs.padding))
                .collect();
            *opened = Some(Arc::new(self.factory.open(&files)?));
        }
        *self.slots.write().unwrap_or_else(|e| e.into_inner()) = opened.clone();
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.with_file(file_id, |file, _| file.read_at(offset, buf))
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.create_unwanted(file_id)?;
        // Kept files swallow the write; the piece hash reads what is on disk.
        self.with_file(file_id, |file, writable| {
            if writable {
                return file.write_at(offset, buf);
            }
            let mut there = vec![0; buf.len()];
            if file.read_at(offset, &mut there).is_err() || there != buf {
                let piece = (self.starts[file_id] + offset) / self.piece_len;
                let mut differing = self.factory.differing.lock();
                differing
                    .as_mut()
                    .unwrap_or_else(|e| e.get_mut())
                    .insert((file_id, piece));
            }
            Ok(())
        })
    }

    /// Never resizes; a write past the end extends the file by itself.
    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        // Nothing is ever written to such a file, and it is ticked now.
        if length == 0 {
            self.create_unwanted(file_id)?;
        }
        Ok(())
    }

    fn remove_file(&self, _file_id: usize, _filename: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn remove_directory_if_empty(&self, _path: &Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        let slots = self.slots.write().unwrap_or_else(|e| e.into_inner()).take();
        Ok(Box::new(GuardedStorage {
            factory: self.factory.clone(),
            slots: RwLock::new(slots),
            starts: self.starts.clone(),
            piece_len: self.piece_len,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{unix_time, FileId, Stamp};
    use std::cell::Cell;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_drive_that_numbers_files_anew_does_not_make_them_strangers() {
        let stamp = |id: FileId, len| Stamp {
            id,
            len,
            mtime: SystemTime::UNIX_EPOCH,
            changed: SystemTime::UNIX_EPOCH,
        };
        let was = stamp(Some((1, 1)), 5);
        assert!(was.still(|| Ok(stamp(Some((1, 1)), 5))));
        assert!(!was.still(|| Ok(stamp(Some((1, 2)), 5))), "another file");
        let looks = Cell::new(1);
        let anew = |len| {
            looks.set(looks.get() + 1);
            Ok(stamp(Some((1, looks.get())), len))
        };
        assert!(was.still(|| anew(5)));
        assert!(!was.still(|| anew(6)), "the length still has to match");
        assert!(!was.still(|| Err(std::io::ErrorKind::NotFound.into())));
    }

    #[test]
    fn a_change_time_before_1970_or_out_of_range_is_no_panic() {
        let epoch = SystemTime::UNIX_EPOCH;
        assert_eq!(unix_time(2, 5), Some(epoch + Duration::new(2, 5)));
        let before = epoch - Duration::from_secs(2) + Duration::from_nanos(5);
        assert_eq!(unix_time(-2, 5), Some(before));
        assert_eq!(unix_time(0, -1), None);
        let _ = (unix_time(i64::MIN, 0), unix_time(i64::MAX, 999_999_999));
    }

    #[test]
    fn a_path_that_leaves_the_folder_is_refused() {
        let out = std::path::Path::new("../x");
        assert!(super::entry(&std::env::temp_dir(), out).is_err());
    }
}
