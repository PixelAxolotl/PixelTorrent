//! The files of a torrent on disk, written only while no other name leads to
//! them.
//!
//! The library holds finished episodes as hard links to the torrent's files. A
//! file that has another name is given up before the first change to it: the
//! torrent's own name gets a copy, and the other name keeps the file as it is.
//! Until then it is seeded as it is, without a copy.

use crate::file_marks::LiveMarks;
use crate::guarded_storage::{file_id, links, read_at, write_at, Stamp};
use crate::relocation::sync_dir;
use librqbit::storage::filesystem::FilesystemStorageFactory;
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};
use std::any::TypeId;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

/// An open file of a torrent.
pub(crate) struct OwnFile {
    file: RwLock<File>,
    path: PathBuf,
    /// Told when the name gets another file, with the index in the torrent.
    marks: Option<(Arc<LiveMarks>, usize)>,
    /// Still to be made sparse, so that writing at its end fills no gap.
    #[cfg(windows)]
    make_sparse: std::sync::atomic::AtomicBool,
}

impl OwnFile {
    pub fn new(file: File, path: PathBuf, marks: Option<(Arc<LiveMarks>, usize)>) -> Self {
        Self {
            file: file.into(),
            path,
            marks,
            #[cfg(windows)]
            make_sparse: false.into(),
        }
    }

    fn sparse(self) -> Self {
        #[cfg(windows)]
        self.make_sparse
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self
    }

    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
        read_at(&file, offset, buf)
    }

    pub fn write_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.change(|file| write_at(file, offset, buf))
    }

    /// Does nothing to a file that has this length.
    fn set_len(&self, len: u64) -> io::Result<()> {
        let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
        let now = file.metadata()?.len();
        drop(file);
        match now == len {
            true => Ok(()),
            false => self.change(|file| file.set_len(len)),
        }
    }

    /// Looks at the names every time: the library gets its link while the file
    /// is open here.
    fn change(&self, run: impl Fn(&File) -> io::Result<()>) -> io::Result<()> {
        let run = |file: &File| {
            #[cfg(windows)]
            if self
                .make_sparse
                .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                mark_sparse(file);
            }
            run(file)
        };
        {
            let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
            if links(&file)? <= 1 {
                return run(&file);
            }
        }
        let mut file = self.file.write().unwrap_or_else(PoisonError::into_inner);
        if links(&file)? > 1 {
            self.leave_to_the_other(&mut file).map_err(|e| {
                let path = self.path.display();
                let why = format!(
                    "{path} is not changed, because it is also linked from another place \
                     (such as the library) and cannot get a copy of its own: {e}"
                );
                io::Error::new(e.kind(), why)
            })?;
        }
        run(&file)
    }

    /// Put a copy at the torrent's name and go on with that.
    fn leave_to_the_other(&self, file: &mut File) -> io::Result<()> {
        if file_id(&File::open(&self.path)?)? != file_id(file)? {
            return Err(io::Error::other("another file has its name now"));
        }
        let before = Stamp::of(&self.path).ok();
        let staging = self.staging();
        // From a copy that a crash cut short; the name is used for nothing else.
        match fs::remove_file(&staging) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut options = OpenOptions::new();
        let copy = options
            .read(true)
            .write(true)
            .create_new(true)
            .open(&staging)?;
        let done = copy_all(file, &copy).and_then(|()| fs::rename(&staging, &self.path));
        if let Err(e) = done {
            drop(copy);
            let _ = fs::remove_file(&staging);
            return Err(e);
        }
        *file = copy;
        if let Some((marks, index)) = &self.marks {
            marks.replaced(*index, before, &self.path);
        }
        log::info!(
            "{} has a copy of its own now; its other name keeps the old file",
            self.path.display()
        );
        // The name leads to a whole file either way.
        if let Some(Err(e)) = self.path.parent().map(sync_dir) {
            log::warn!("cannot sync the folder of {}: {e}", self.path.display());
        }
        Ok(())
    }

    /// In the same folder, and short however long the file's own name is.
    fn staging(&self) -> PathBuf {
        let name = self.path.file_name().unwrap_or_default();
        let sum = crate::verification::sha1(name.to_string_lossy().as_bytes());
        let sum: String = sum[..8].iter().map(|b| format!("{b:02x}")).collect();
        self.path.with_file_name(format!(".pixeltorrent-{sum}.own"))
    }
}

/// From the open file, not from whatever has its name.
fn copy_all(from: &File, mut to: &File) -> io::Result<()> {
    let meta = from.metadata()?;
    let mut buf = vec![0; 1 << 20];
    let mut at = 0;
    while at < meta.len() {
        let n = (meta.len() - at).min(buf.len() as u64) as usize;
        read_at(from, at, &mut buf[..n])?;
        to.write_all(&buf[..n])?;
        at += n as u64;
    }
    to.set_permissions(meta.permissions())?;
    to.sync_all()
}

/// Only saves time and space, so a drive that cannot do it is fine.
#[cfg(windows)]
fn mark_sparse(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let mut returned = 0;
    // SAFETY: the handle is open, and this control code takes no buffers.
    unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_SET_SPARSE,
            null(),
            0,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        );
    }
}

/// Like librqbit's `FilesystemStorageFactory` with `overwrite`, for [`OwnFile`]s.
#[derive(Clone)]
pub(crate) struct OwnFilesFactory {
    pub root: PathBuf,
    /// The ticked files, `None` for all.
    pub only: Option<Vec<usize>>,
    pub marks: Arc<LiveMarks>,
}

impl StorageFactory for OwnFilesFactory {
    type Storage = OwnFiles;

    fn create(&self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> anyhow::Result<OwnFiles> {
        Ok(OwnFiles {
            factory: self.clone(),
            slots: RwLock::default(),
        })
    }

    /// To librqbit this is its own storage: plain files in the output folder.
    fn is_type_id(&self, type_id: TypeId) -> bool {
        [
            TypeId::of::<Self>(),
            TypeId::of::<FilesystemStorageFactory>(),
        ]
        .contains(&type_id)
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

struct Slot {
    path: PathBuf,
    /// Empty while an unticked file is not there.
    file: OnceLock<OwnFile>,
    /// Held while that is created.
    making: Mutex<()>,
}

/// By file index, `None` for padding.
type Slots = Arc<Vec<Option<Slot>>>;

pub(crate) struct OwnFiles {
    factory: OwnFilesFactory,
    slots: RwLock<Slots>,
}

impl OwnFiles {
    /// Not under the lock, which would make a pause wait for a long copy.
    fn with<T>(
        &self,
        index: usize,
        run: impl FnOnce(&Slot) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let slots = self.slots.read().unwrap_or_else(PoisonError::into_inner);
        let slots = slots.clone();
        let slot = slots.get(index).and_then(Option::as_ref);
        run(slot.ok_or_else(|| anyhow::anyhow!("no such file"))?)
    }

    fn opened(&self, file: File, path: &Path, index: usize) -> OwnFile {
        let marks = Some((self.factory.marks.clone(), index));
        OwnFile::new(file, path.to_path_buf(), marks).sparse()
    }

    /// The file to write to. One that appeared since the open is not ours.
    fn to_write<'a>(&self, slot: &'a Slot, index: usize) -> anyhow::Result<&'a OwnFile> {
        let _making = slot.making.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.file.get().is_none() {
            let failed = |e| anyhow::anyhow!("error creating {}: {e}", slot.path.display());
            create_parent(&slot.path).map_err(failed)?;
            let mut options = OpenOptions::new();
            let options = options.read(true).write(true).create_new(true);
            let file = options.open(&slot.path).map_err(failed)?;
            let _ = slot.file.set(self.opened(file, &slot.path, index));
        }
        slot.file.get().ok_or_else(|| anyhow::anyhow!("no file"))
    }
}

fn create_parent(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

impl TorrentStorage for OwnFiles {
    fn init(&mut self, _: &ManagedTorrentShared, metadata: &TorrentMetadata) -> anyhow::Result<()> {
        let mut slots = Vec::with_capacity(metadata.file_infos.len());
        for (index, info) in metadata.file_infos.iter().enumerate() {
            if info.attrs.padding {
                slots.push(None);
                continue;
            }
            let path = self.factory.root.join(&info.relative_filename);
            let ticked = self
                .factory
                .only
                .as_ref()
                .is_none_or(|o| o.contains(&index));
            let absent =
                || fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
            let file = OnceLock::new();
            // An unticked file is created when a piece it shares is written.
            if ticked || !absent() {
                let failed = |e| anyhow::anyhow!("error opening {}: {e}", path.display());
                create_parent(&path).map_err(failed)?;
                let mut options = OpenOptions::new();
                let options = options.read(true).write(true).create(true).truncate(false);
                let opened = options.open(&path).map_err(failed)?;
                let _ = file.set(self.opened(opened, &path, index));
            }
            slots.push(Some(Slot {
                path,
                file,
                making: Mutex::default(),
            }));
        }
        self.slots = RwLock::new(slots.into());
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.with(file_id, |slot| {
            let file = slot.file.get();
            let file = file.ok_or_else(|| anyhow::anyhow!("there is no file"))?;
            Ok(file.read_at(offset, buf)?)
        })
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.with(file_id, |slot| {
            Ok(self.to_write(slot, file_id)?.write_at(offset, buf)?)
        })
    }

    fn remove_file(&self, _file_id: usize, filename: &Path) -> anyhow::Result<()> {
        Ok(fs::remove_file(self.factory.root.join(filename))?)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        // `remove_dir` takes only an empty folder.
        match fs::remove_dir(self.factory.root.join(path)) {
            Err(e) if e.kind() != io::ErrorKind::DirectoryNotEmpty => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        self.with(file_id, |slot| {
            Ok(self.to_write(slot, file_id)?.set_len(length)?)
        })
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        let mut slots = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        Ok(Box::new(Self {
            factory: self.factory.clone(),
            slots: RwLock::new(std::mem::take(&mut *slots)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of its own under `a`, open for writing.
    fn open(name: &str) -> (PathBuf, OwnFile) {
        let dir = std::env::temp_dir().join(format!("pt-own-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a"), b"episode").unwrap();
        let mut options = OpenOptions::new();
        let file = options.read(true).write(true).open(dir.join("a")).unwrap();
        let own = OwnFile::new(file, dir.join("a"), None).sparse();
        (dir, own)
    }

    fn names(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn a_link_made_while_the_file_is_open_is_not_written_to() {
        let (dir, own) = open("late");
        own.write_at(0, b"E").unwrap();
        fs::hard_link(dir.join("a"), dir.join("library")).unwrap();
        // What a crash left.
        fs::write(own.staging(), b"half").unwrap();
        own.set_len(7).unwrap();
        assert_eq!(links(&File::open(dir.join("a")).unwrap()).unwrap(), 2);
        own.write_at(1, b"P").unwrap();
        own.write_at(2, b"I").unwrap();
        assert_eq!(fs::read(dir.join("library")).unwrap(), b"Episode");
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"EPIsode");
        // Reads go to the new file as well, and the next link counts again.
        let mut there = [0; 7];
        own.read_at(0, &mut there).unwrap();
        assert_eq!(&there, b"EPIsode");
        fs::hard_link(dir.join("a"), dir.join("second")).unwrap();
        own.set_len(3).unwrap();
        assert_eq!(fs::read(dir.join("second")).unwrap(), b"EPIsode");
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"EPI");
        assert_eq!(names(&dir), 3, "no staging file is left");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_is_refused_when_there_can_be_no_copy() {
        let (dir, own) = open("refused");
        fs::hard_link(dir.join("a"), dir.join("library")).unwrap();
        // A folder that is not empty is in the way.
        fs::create_dir_all(own.staging().join("x")).unwrap();
        let said = own.write_at(0, b"E").unwrap_err().to_string();
        assert!(said.contains("also linked"), "{said}");
        fs::remove_dir_all(own.staging()).unwrap();
        // The name leads to another file, which is not replaced.
        fs::write(dir.join("new"), b"theirs").unwrap();
        fs::remove_file(dir.join("a")).unwrap();
        fs::hard_link(dir.join("library"), dir.join("third")).unwrap();
        fs::rename(dir.join("new"), dir.join("a")).unwrap();
        own.write_at(0, b"E").unwrap_err();
        assert_eq!(fs::read(dir.join("library")).unwrap(), b"episode");
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"theirs");
        assert_eq!(names(&dir), 3);
        let _ = fs::remove_dir_all(&dir);
    }
}
