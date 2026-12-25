//! Which files on disk are the ones a torrent wrote to or took over, so that
//! Delete data can tell them from files that came in their place later.
//!
//! The marks are taken by the storage, on librqbit's threads. A file that does
//! not fit its mark is only in doubt: the piece hashes have the last word.

use crate::guarded_storage::Stamp;
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};
use serde::{Deserialize, Serialize};
use std::any::TypeId;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The clock of a file system is coarser than the one of the app.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

/// Times are nanoseconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    /// File index or inode. The volume is left out: Linux numbers some anew at
    /// every start.
    id: u64,
    /// When the torrent was opened.
    mtime: u64,
    /// The app's last write, 0 for none.
    written: u64,
    /// Not finished when this was saved: after a crash, later writes of the app
    /// are not in it.
    #[serde(skip)]
    going_on: bool,
}

fn nanos(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_nanos() as u64
}

impl Mark {
    fn new(stamp: &Stamp, written: u64) -> Option<Self> {
        Some(Self {
            id: stamp.id?.1,
            mtime: nanos(stamp.mtime),
            written,
            going_on: false,
        })
    }

    /// Still the same file, and nobody but the app wrote to it.
    fn fits(&self, stamp: &Stamp) -> bool {
        let mtime = nanos(stamp.mtime);
        let ours =
            self.written > 0 && mtime.abs_diff(self.written) <= CLOCK_SLACK.as_nanos() as u64;
        stamp.id.is_some_and(|(_, id)| id == self.id)
            && (mtime == self.mtime || ours || (self.going_on && mtime > self.written))
    }
}

/// The marks of one torrent as they are saved; `None` for a file in doubt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMarks {
    root: PathBuf,
    files: BTreeMap<usize, Option<Mark>>,
}

impl FileMarks {
    pub(crate) fn is_for(&self, root: &Path) -> bool {
        self.root == root
    }

    /// Which files were unfinished when these were saved.
    pub(crate) fn not_done(&mut self, unfinished: impl Fn(usize) -> bool) {
        for (file, mark) in &mut self.files {
            if let Some(mark) = mark {
                mark.going_on = unfinished(*file);
            }
        }
    }

    pub(crate) fn fits(&self, file: usize, stamp: &Stamp) -> bool {
        let mark = self.files.get(&file).copied().flatten();
        mark.is_some_and(|mark| mark.fits(stamp))
    }
}

/// The marks of a torrent while the app runs.
#[derive(Debug)]
pub(crate) struct LiveMarks {
    root: PathBuf,
    /// `None` until the torrent was opened once.
    files: Mutex<Option<BTreeMap<usize, Option<Mark>>>>,
}

impl LiveMarks {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            files: Mutex::default(),
        }
    }

    pub fn from_saved(saved: FileMarks) -> Self {
        Self {
            root: saved.root,
            files: Mutex::new(Some(saved.files)),
        }
    }

    pub fn is_for(&self, root: &Path) -> bool {
        self.root == root
    }

    pub fn to_save(&self) -> Option<FileMarks> {
        Some(FileMarks {
            root: self.root.clone(),
            files: self.lock().clone()?,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<BTreeMap<usize, Option<Mark>>>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The torrent was opened: `before` and `after` are its files around that.
    /// At the first open it takes over what is there, checks it and writes the
    /// rest. After that, a file that does not fit its mark is someone else's.
    fn opened(&self, before: &[io::Result<Stamp>], after: &[io::Result<Stamp>]) {
        let mut files = self.lock();
        let known = files.take();
        let marks = before.iter().zip(after).enumerate();
        let marks = marks.filter_map(|(i, (before, after))| {
            let now = match after {
                Ok(now) => now,
                Err(e) if is_missing(e) => return None,
                Err(_) => return Some((i, None)),
            };
            let written = match (before, &known) {
                (Err(e), _) if is_missing(e) => Some(0),
                (Ok(_), None) => Some(0),
                (Ok(was), Some(known)) => {
                    let mark = known.get(&i).copied().flatten();
                    mark.filter(|mark| mark.fits(was)).map(|m| m.written)
                }
                (Err(_), _) => None,
            };
            Some((i, written.and_then(|written| Mark::new(now, written))))
        });
        *files = Some(marks.collect());
    }

    /// The app itself just made these files, for the open that follows. At the
    /// first open there is nothing to tell them from: it takes over all files.
    pub fn created(&self, made: &[(usize, PathBuf)]) {
        if let Some(files) = &mut *self.lock() {
            for (file, path) in made {
                let stamp = Stamp::of(path).ok();
                files.insert(*file, stamp.and_then(|stamp| Mark::new(&stamp, 0)));
            }
        }
    }

    /// The files the app wrote to that nobody else changed since.
    fn written(&self, paths: &[Option<PathBuf>]) -> Vec<(usize, Mark)> {
        let files = self.lock().clone().unwrap_or_default();
        let ours = |(file, mark): (usize, Option<Mark>)| {
            let mark = mark.filter(|mark| mark.written > 0)?;
            let stamp = Stamp::of(paths.get(file)?.as_ref()?).ok()?;
            mark.fits(&stamp).then_some((file, mark))
        };
        files.into_iter().filter_map(ours).collect()
    }

    /// The handles on the files that were `written` are closed. Windows sets the
    /// time of the last write only then, however long ago that write was.
    fn closed(&self, written: &[(usize, Mark)], paths: &[Option<PathBuf>]) {
        for (file, was) in written {
            let path = paths.get(*file).and_then(Option::as_ref);
            let Some(now) = path.and_then(|path| Stamp::of(path).ok()) else {
                continue;
            };
            let mut files = self.lock();
            let mark = files.as_mut().and_then(|files| files.get_mut(file));
            // Not when it was opened or written again meanwhile.
            if let Some(mark) = mark.filter(|mark| **mark == Some(*was)) {
                *mark = Mark::new(&now, was.written).filter(|mark| mark.id == was.id);
            }
        }
    }

    /// The app itself put another file at `path`, which was `before`. A file
    /// in doubt stays in doubt, as this one has the same content.
    pub fn replaced(&self, file: usize, before: Option<Stamp>, path: &Path) {
        let mut files = self.lock();
        let Some(mark) = files.as_mut().and_then(|files| files.get_mut(&file)) else {
            return;
        };
        let ours = mark.zip(before).is_some_and(|(m, was)| m.fits(&was));
        let now = Stamp::of(path).ok().filter(|_| ours);
        *mark = now.and_then(|now| Mark::new(&now, nanos(SystemTime::now())));
    }

    fn wrote(&self, file: usize, path: &Path) {
        let now = nanos(SystemTime::now());
        let mut files = self.lock();
        let mark = files
            .get_or_insert_default()
            .entry(file)
            .or_insert_with(|| {
                // It was not there before this write.
                Stamp::of(path)
                    .ok()
                    .and_then(|stamp| Mark::new(&stamp, now))
            });
        if let Some(mark) = mark {
            mark.written = now;
        }
    }
}

fn is_missing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

/// Storage that keeps the marks of the files `inner` opens in `root`.
pub(crate) struct MarkedStorageFactory {
    pub inner: BoxStorageFactory,
    /// Where the files are, by whatever name.
    pub root: PathBuf,
    pub marks: Arc<LiveMarks>,
}

impl StorageFactory for MarkedStorageFactory {
    type Storage = MarkedStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<MarkedStorage> {
        let files = metadata.file_infos.iter();
        let paths = files.map(|f| (!f.attrs.padding).then(|| self.root.join(&f.relative_filename)));
        Ok(MarkedStorage {
            inner: self.inner.create(shared, metadata)?,
            closing: Closing::default(),
            paths: paths.collect(),
            marks: self.marks.clone(),
        })
    }

    fn is_type_id(&self, type_id: TypeId) -> bool {
        self.inner.is_type_id(type_id)
    }

    fn clone_box(&self) -> BoxStorageFactory {
        Self {
            inner: self.inner.clone_box(),
            root: self.root.clone(),
            marks: self.marks.clone(),
        }
        .boxed()
    }
}

/// By file index, `None` for padding.
type Paths = Arc<[Option<PathBuf>]>;

pub(crate) struct MarkedStorage {
    inner: Box<dyn TorrentStorage>,
    /// After `inner`, as fields are dropped in this order.
    closing: Closing,
    paths: Paths,
    marks: Arc<LiveMarks>,
}

/// Notes the times of the written files once the storage has closed them.
#[derive(Default)]
struct Closing {
    /// The handles went to another storage.
    taken: AtomicBool,
    written: Vec<(usize, Mark)>,
    of: Option<(Arc<LiveMarks>, Paths)>,
}

impl Drop for MarkedStorage {
    fn drop(&mut self) {
        if !self.closing.taken.load(Ordering::Relaxed) {
            self.closing.written = self.marks.written(&self.paths);
            self.closing.of = Some((self.marks.clone(), self.paths.clone()));
        }
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        if let Some((marks, paths)) = &self.of {
            marks.closed(&self.written, paths);
        }
    }
}

impl MarkedStorage {
    fn look(&self) -> Vec<io::Result<Stamp>> {
        let look = |path: &Option<PathBuf>| match path {
            Some(path) => Stamp::of(path),
            None => Err(io::ErrorKind::NotFound.into()),
        };
        self.paths.iter().map(look).collect()
    }

    fn wrote(&self, file: usize) {
        if let Some(Some(path)) = self.paths.get(file) {
            self.marks.wrote(file, path);
        }
    }
}

impl TorrentStorage for MarkedStorage {
    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        let before = self.look();
        self.inner.init(shared, metadata)?;
        self.marks.opened(&before, &self.look());
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.inner.pread_exact(file_id, offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.inner.pwrite_all(file_id, offset, buf)?;
        self.wrote(file_id);
        Ok(())
    }

    fn pwrite_all_vectored(
        &self,
        file_id: usize,
        offset: u64,
        bufs: [io::IoSlice<'_>; 2],
    ) -> anyhow::Result<usize> {
        let written = self.inner.pwrite_all_vectored(file_id, offset, bufs)?;
        self.wrote(file_id);
        Ok(written)
    }

    fn remove_file(&self, file_id: usize, filename: &Path) -> anyhow::Result<()> {
        self.inner.remove_file(file_id, filename)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        self.inner.remove_directory_if_empty(path)
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        let look = || Stamp::of(self.paths.get(file_id)?.as_ref()?).ok();
        let before = look().map(|s| (s.len, s.mtime));
        self.inner.ensure_file_length(file_id, length)?;
        // Nothing is done to a file that has its length.
        if look().map(|s| (s.len, s.mtime)) != before {
            self.wrote(file_id);
        }
        Ok(())
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        let inner = self.inner.take()?;
        self.closing.taken.store(true, Ordering::Relaxed);
        Ok(Box::new(Self {
            inner,
            closing: Closing::default(),
            paths: self.paths.clone(),
            marks: self.marks.clone(),
        }))
    }
    // `on_piece_completed` stays the default: neither storage uses it.
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets the time of the last write when it is closed, as NTFS does.
    struct SetsTimeOnClose(PathBuf);

    const LATER: Duration = Duration::from_secs(3_600);

    impl Drop for SetsTimeOnClose {
        fn drop(&mut self) {
            let file = std::fs::File::options().write(true).open(&self.0).unwrap();
            file.set_modified(SystemTime::now() + LATER).unwrap();
        }
    }

    impl TorrentStorage for SetsTimeOnClose {
        fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<()> {
            Ok(())
        }
        fn pread_exact(&self, _: usize, _: u64, _: &mut [u8]) -> anyhow::Result<()> {
            Ok(())
        }
        fn pwrite_all(&self, _: usize, _: u64, buf: &[u8]) -> anyhow::Result<()> {
            Ok(std::fs::write(&self.0, buf)?)
        }
        fn remove_file(&self, _: usize, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn remove_directory_if_empty(&self, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn ensure_file_length(&self, _: usize, _: u64) -> anyhow::Result<()> {
            Ok(())
        }
        fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
            anyhow::bail!("not used")
        }
    }

    #[test]
    fn a_file_whose_time_is_set_when_it_is_closed_is_still_the_torrents() {
        let dir = std::env::temp_dir().join(format!("pt-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for replaced in [false, true] {
            let path = dir.join(format!("{replaced}.bin"));
            let _ = std::fs::remove_file(&path);
            let marks = Arc::new(LiveMarks::new(dir.clone()));
            let storage = MarkedStorage {
                inner: Box::new(SetsTimeOnClose(path.clone())),
                closing: Closing::default(),
                paths: vec![Some(path.clone())].into(),
                marks: marks.clone(),
            };
            storage.pwrite_all(0, 0, b"ours").unwrap();
            if replaced {
                std::fs::write(dir.join("other"), b"mine").unwrap();
                std::fs::rename(dir.join("other"), &path).unwrap();
            }
            drop(storage);
            let stamp = Stamp::of(&path).unwrap();
            assert!(stamp.mtime > SystemTime::now() + LATER / 2);
            let saved = marks.to_save().unwrap();
            assert_eq!(saved.fits(0, &stamp), !replaced);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
