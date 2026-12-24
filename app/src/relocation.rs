//! Safe relocation for Set location (PT-12): copy, verify, commit, clean up.
//!
//! A journal in the store makes an interrupted move recoverable after a
//! restart. Originals are never overwritten or deleted until the destination
//! has been verified and the engine has committed the new location.

use crate::guarded_storage::{file_id, FileId};
use crate::store::{Store, StoreError};
use crate::verification;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};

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
    /// Every file this move made; `None` in the journal of an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<Vec<Created>>,
    /// Unticked files that go with the originals; see `leftovers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leftovers: Vec<(String, Stamp)>,
}

impl RelocationJournal {
    /// The old folder holds this torrent only: it is not the save folder.
    fn own_folder(&self) -> bool {
        !self.new_output_dir.is_empty()
            && normalize_path(Path::new(&self.new_base))
                != normalize_path(Path::new(&self.new_output_dir))
    }
}

/// Length and modified time (nanoseconds since 1970).
pub type Stamp = (u64, Option<u64>);

/// A file made by a move. Only what still is that file is removed again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    path: String,
    /// The staging file, in the same folder.
    part: String,
    id: FileId,
    /// The finished file and its original; `None` while it is copied.
    done: Option<(Stamp, Stamp)>,
}

fn stamp(meta: &fs::Metadata) -> Stamp {
    let time = meta.modified().ok();
    let time = time.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    (meta.len(), time.map(|t| t.as_nanos() as u64))
}

fn stamp_at(path: &Path) -> Option<Stamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    meta.is_file().then(|| stamp(&meta))
}

impl Created {
    fn still_at(&self, path: &Path) -> bool {
        let id = fs::File::open(path).and_then(|f| file_id(&f)).ok();
        stamp_at(path).is_some_and(|now| {
            id == Some(self.id) && self.done.map_or(self.id.is_some(), |(made, _)| made == now)
        })
    }
}

static MOVES: Mutex<()> = Mutex::new(());

/// Serialize in-process moves so the single recovery journal is never
/// overwritten by two concurrent relocations (menu + autorun completion).
pub fn move_guard() -> MutexGuard<'static, ()> {
    MOVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `move_guard` for a thread that must not wait; `None` while a move runs.
pub fn try_move_guard() -> Option<MutexGuard<'static, ()>> {
    match MOVES.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Torrent bytes + selected file indexes used to verify a destination.
pub struct VerifySource<'a> {
    pub bytes: &'a [u8],
    pub selected: Option<&'a HashSet<usize>>,
    /// Files that were there before the torrent was.
    pub kept: &'a [usize],
    /// See `RelocatePlan::had`.
    pub had: Option<&'a [bool]>,
}

impl VerifySource<'_> {
    /// How many pieces the copy at fault lost: those the torrent has, or whose
    /// original at `old_base` verifies. The others were never downloaded.
    fn lost(
        &self,
        copy: &verification::VerificationReport,
        old_base: &Path,
    ) -> Result<usize, String> {
        use verification::PieceOutcome::{Damaged, Missing, Verified};
        let bad = |p: &&verification::PieceReport| matches!(p.outcome, Damaged | Missing);
        let bad: HashSet<u64> = copy
            .pieces
            .iter()
            .filter(bad)
            .map(|p| p.index.into())
            .collect();
        let Some(had) = self.had else {
            return Ok(bad.len());
        };
        let lost = bad.iter().filter(|p| had.get(**p as usize) == Some(&true));
        let lost = lost.count();
        if lost > 0 || bad.is_empty() {
            return Ok(lost);
        }
        let starts = copy.files.iter().scan(0, |end, file| {
            let start = *end;
            *end += file.len;
            Some(start)
        });
        let starts: Vec<u64> = starts.collect();
        let piece_len = u64::from(copy.piece_length);
        let mut unreadable = None;
        let originals =
            verification::verify_with(self.bytes, self.selected, |i, path, at, buf| {
                if !bad.contains(&((starts[i] + at) / piece_len)) {
                    return Ok(false);
                }
                let path = old_base.join(path);
                // A ticked file was there to be copied, so it counts when it is gone.
                let there = match self.selected.is_none_or(|set| set.contains(&i)) {
                    true => fs::metadata(&path).map(|_| ()),
                    false => Ok(()),
                };
                let read = there.and_then(|()| verification::read_exact_at(&path, at, buf));
                if let Err(e) = &read {
                    unreadable
                        .get_or_insert_with(|| format!("cannot read {}: {e}", path.display()));
                }
                read
            })?;
        if let Some(e) = unreadable {
            return Err(e);
        }
        let verified = originals.pieces.iter().filter(|p| p.outcome == Verified);
        Ok(verified.count())
    }
}

/// A piece shared with an unticked file cannot be hashed at the new place, as
/// that file is not copied: there the copy has to equal the original.
fn compare_unchecked(
    copy: &verification::VerificationReport,
    old_base: &Path,
    new_base: &Path,
) -> Result<(), String> {
    let piece_len = u64::from(copy.piece_length);
    let mut start = 0;
    for file in &copy.files {
        let end = start + file.len;
        if file.outcome != verification::FileOutcome::Skipped {
            for piece in start / piece_len..end.div_ceil(piece_len) {
                if copy.pieces[piece as usize].outcome != verification::PieceOutcome::Skipped {
                    continue;
                }
                let from = start.max(piece * piece_len);
                let len = end.min((piece + 1) * piece_len) - from;
                let read = |base: &Path| {
                    let path = base.join(&file.path);
                    read_part(&path, from - start, len)
                        .map_err(|e| format!("cannot read {}: {e}", path.display()))
                };
                if read(old_base)? != read(new_base)? {
                    return Err(format!(
                        "the copy of {} differs from the original",
                        file.path
                    ));
                }
            }
        }
        start = end;
    }
    Ok(())
}

/// Fewer than `len` bytes when the file ends before that.
fn read_part(path: &Path, at: u64, len: u64) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(path)?;
    file.seek(io::SeekFrom::Start(at))?;
    let mut part = Vec::new();
    file.take(len).read_to_end(&mut part)?;
    Ok(part)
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

fn already_there(dest: &Path) -> String {
    format!(
        "destination already contains {} (nothing was overwritten)",
        dest.display()
    )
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
            return Err(already_there(&dest));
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
    for p in missing.into_iter().rev() {
        match fs::create_dir(&p) {
            Ok(()) => created.push(p.to_string_lossy().into_owned()),
            Err(_) if p.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The returned text names what is still there under the names of this move.
fn cleanup_destination(journal: &RelocationJournal) -> Option<String> {
    let (old_base, new_base) = (Path::new(&journal.old_base), Path::new(&journal.new_base));
    // Never the last copy: the original must be there too.
    let spare = |rel: &Path, part: bool| {
        let original = fs::metadata(old_base.join(rel)).map(|m| m.len());
        let copy = fs::metadata(new_base.join(rel)).map(|m| m.len());
        matches!((original, copy), (Ok(o), Ok(c)) if o == c || (part && o > c))
    };
    for file in journal.created.iter().flatten().rev() {
        let (Ok(rel), Ok(part)) = (safe_relative(&file.path), safe_relative(&file.part)) else {
            continue;
        };
        if spare(&rel, file.done.is_none()) && file.still_at(&new_base.join(&rel)) {
            let _ = fs::remove_file(new_base.join(&rel));
        }
        // Made by this move under a name of its own.
        let _ = fs::remove_file(new_base.join(part));
    }
    // An older version did not note which files it made.
    let copied = journal.copied.iter().filter(|_| journal.created.is_none());
    for rel in copied.rev().filter_map(|rel| safe_relative(rel).ok()) {
        if spare(&rel, false) {
            let _ = fs::remove_file(new_base.join(&rel));
        }
    }
    let mut dirs: Vec<PathBuf> = journal.created_dirs.iter().map(PathBuf::from).collect();
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in dirs {
        let _ = fs::remove_dir(&dir);
    }
    let made = journal.created.iter().flatten().map(|c| &c.path);
    let mut left: Vec<&str> = made.chain(&journal.copied).map(String::as_str).collect();
    left.retain(|rel| safe_relative(rel).is_ok_and(|rel| path_exists(&new_base.join(rel))));
    left.sort_unstable();
    left.dedup();
    (!left.is_empty()).then(|| {
        format!(
            "{} was left in {}: it may not be a copy this move made",
            left.join(", "),
            new_base.display()
        )
    })
}

/// Undo a move that did not commit: the engine still uses the originals.
pub fn roll_back(store: &Store, journal: &RelocationJournal) {
    cleanup_destination(journal);
    if let Err(e) = store.clear_relocation_journal() {
        log::error!("relocation: cannot clear the journal: {e}");
    }
}

/// Unticked files at the old place that hold nothing but the end of a piece the
/// torrent needed for a ticked file, or nothing at all. Only the piece hash and
/// zeros prove that; a complete file, or one with other bytes, is not listed.
fn leftovers(source: &VerifySource<'_>, old_base: &Path, own_folder: bool) -> Vec<(String, Stamp)> {
    let (Some(ticked), Ok((piece_len, files))) = (
        source.selected,
        crate::reattach::torrent_files(source.bytes),
    ) else {
        return Vec::new();
    };
    let (mut starts, mut shared, mut start) = (Vec::new(), HashSet::new(), 0);
    for (i, file) in files.iter().enumerate() {
        starts.push(start);
        if file.len > 0 && !file.padding && ticked.contains(&i) {
            shared.extend([start / piece_len, (start + file.len - 1) / piece_len]);
        }
        start += file.len;
    }
    let mut empty = Vec::new();
    let mut maybe: HashMap<usize, Stamp> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        if file.padding || file.len == 0 || ticked.contains(&i) || source.kept.contains(&i) {
            continue;
        }
        let Ok(Some(meta)) = crate::guarded_storage::entry(old_base, &file.path) else {
            continue;
        };
        if meta.len() == 0 && own_folder {
            empty.push((i, stamp(&meta)));
        } else if (1..=file.len).contains(&meta.len()) {
            maybe.insert(i, stamp(&meta));
        }
    }
    // The pieces each file has bytes in; `None` once there are bytes of its own.
    let mut filled: HashMap<usize, Option<HashSet<u64>>> =
        maybe.keys().map(|i| (*i, Some(HashSet::new()))).collect();
    let wanted: HashSet<usize> = maybe.keys().copied().collect();
    let report = verification::verify_with(source.bytes, Some(&wanted), |i, path, offset, buf| {
        let piece = (starts[i] + offset) / piece_len;
        if filled.get(&i).is_some_and(Option::is_none) {
            return Ok(false);
        }
        let mut file = fs::File::open(old_base.join(path))?;
        file.seek(io::SeekFrom::Start(offset))?;
        let mut read = 0;
        while read < buf.len() {
            match file.read(&mut buf[read..])? {
                0 => break,
                n => read += n,
            }
        }
        if let Some(pieces) = filled.get_mut(&i) {
            if buf[..read].iter().any(|b| *b != 0) {
                match pieces {
                    Some(pieces) if shared.contains(&piece) => {
                        pieces.insert(piece);
                    }
                    _ => *pieces = None,
                }
            }
        }
        Ok(read == buf.len())
    });
    let Ok(report) = report else {
        return Vec::new();
    };
    let verified = |piece: &u64| {
        let piece = report.pieces.get(*piece as usize);
        piece.is_some_and(|p| p.outcome == verification::PieceOutcome::Verified)
    };
    maybe.retain(|i, _| {
        let pieces = filled.get(i).and_then(Option::as_ref);
        report.files[*i].outcome != verification::FileOutcome::Ok
            && pieces.is_some_and(|p| !p.is_empty() && p.iter().all(verified))
    });
    let names = maybe.into_iter().chain(empty);
    names
        .map(|(i, stamp)| (files[i].path.to_string_lossy().into_owned(), stamp))
        .collect()
}

/// Delete the originals of files that are at the new place. One that changed
/// since it was copied stays; the returned text names those.
fn cleanup_originals(journal: &RelocationJournal) -> Option<String> {
    let (old_base, files) = (Path::new(&journal.old_base), &journal.copied);
    let mut changed = Vec::new();
    for rel in files {
        if let Ok(relative) = safe_relative(rel) {
            let src = old_base.join(&relative);
            let Some(now) = stamp_at(&src) else {
                continue;
            };
            let there = fs::metadata(Path::new(&journal.new_base).join(relative));
            let mut made = journal.created.iter().flatten().filter(|c| c.path == *rel);
            let same = made.all(|c| c.done.is_some_and(|(_, original)| original == now));
            if same && there.is_ok_and(|m| m.len() == now.0) {
                let _ = fs::remove_file(&src);
            } else {
                changed.push(rel.as_str());
            }
        }
    }
    for (rel, seen) in &journal.leftovers {
        if let Ok(relative) = safe_relative(rel) {
            let src = old_base.join(relative);
            if stamp_at(&src) == Some(*seen) {
                let _ = fs::remove_file(&src);
            }
        }
    }
    // Remove now-empty directories, old_base only when it is the torrent's own.
    let own_folder = journal.own_folder();
    let mut dirs: Vec<PathBuf> = files
        .iter()
        .chain(journal.leftovers.iter().map(|(rel, _)| rel))
        .filter_map(|rel| safe_relative(rel).ok())
        .flat_map(|rel| {
            let above = rel.ancestors().skip(1);
            above.map(|dir| old_base.join(dir)).collect::<Vec<_>>()
        })
        .collect();
    dirs.sort_by_key(|p| (std::cmp::Reverse(p.components().count()), p.clone()));
    dirs.dedup();
    for dir in dirs {
        // `remove_dir` takes only an empty folder, but also a link to a full one.
        let folder = fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir());
        if folder && (dir != old_base || own_folder) {
            let _ = fs::remove_dir(&dir);
        }
    }
    (!changed.is_empty()).then(|| {
        format!(
            "{} was left in {}: it changed since it was copied, or the copy is not there",
            changed.join(", "),
            old_base.display()
        )
    })
}

/// Copy `from` into the new file `to`.
fn copy_into(from: &Path, to: &mut fs::File) -> io::Result<()> {
    let mut input = fs::File::open(from)?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            return to.sync_all();
        }
        to.write_all(&buf[..n])?;
    }
}

/// Give a finished staging file its name. This never replaces anything, also
/// not what appeared there just now. `Some` is the file to fill where the drive
/// has no hard links (FAT, some shares).
fn publish(
    part: &Path,
    dest: &Path,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Option<fs::File>> {
    match link(part, dest) {
        Ok(()) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => fs::File::create_new(dest).map(Some),
    }
}

fn save_journal(store: &Store, journal: &RelocationJournal) -> Result<(), String> {
    store
        .save_relocation_journal(journal)
        .map_err(|e| format!("cannot save relocation journal: {e}"))
}

/// What a normal open at `base` would change: a ticked file with bytes after its
/// end is cut there, and an unticked file that is already there and shares a
/// piece nobody could check is written into when that piece is fetched.
pub fn safe_to_open(
    report: &verification::VerificationReport,
    padding: &HashSet<usize>,
    base: &Path,
) -> Result<(), String> {
    let piece_len = u64::from(report.piece_length);
    let unknown: HashSet<u64> = report
        .pieces
        .iter()
        .filter(|p| p.outcome == verification::PieceOutcome::Skipped)
        .map(|p| u64::from(p.index))
        .collect();
    let (mut start, mut ticked, mut theirs) = (0, HashSet::new(), Vec::new());
    for file in &report.files {
        let end = start + file.len;
        let pieces = (start / piece_len..end.div_ceil(piece_len)).filter(|p| unknown.contains(p));
        let len = fs::metadata(base.join(&file.path)).map_or(0, |m| m.len());
        if file.outcome != verification::FileOutcome::Skipped {
            if len > file.len {
                return Err(format!(
                    "{} in {} is longer than in the torrent; nothing was changed",
                    file.path,
                    base.display()
                ));
            }
            ticked.extend(pieces);
        } else if !padding.contains(&file.index) && len > 0 {
            theirs.push((file, pieces.collect::<Vec<_>>()));
        }
        start = end;
    }
    match theirs
        .iter()
        .find(|(_, pieces)| pieces.iter().any(|p| ticked.contains(p)))
    {
        Some((file, _)) => Err(format!(
            "{} is already in {}; nothing was changed",
            file.path,
            base.display()
        )),
        None => Ok(()),
    }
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
    // There is one journal: first finish what an earlier move left behind.
    let earlier = recover_pending(store)
        .map_err(|e| format!("an earlier move could not be finished, so none can start: {e}"))?;
    if let Some(note) = earlier {
        log::info!("relocation: {note}");
    }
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
        created: Some(Vec::new()),
        leftovers: Vec::new(),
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
            // Before the first byte is read, so an edit during the copy shows.
            let original = stamp_at(&src);
            if let Some(parent) = dest.parent() {
                create_dirs_tracked(parent, &mut journal.created_dirs)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            // Copy to a staging file first, so no other program sees half a file.
            let time = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
            let (pid, time) = (std::process::id(), time.as_nanos());
            let part = relative.with_file_name(format!(".pixeltorrent-{pid}-{time}-{index}.part"));
            let failed = |e: io::Error| format!("cannot copy {}: {e}", src.display());
            let mut output = fs::File::create_new(new_base.join(&part)).map_err(failed)?;
            let made = journal.created.get_or_insert_default();
            made.push(Created {
                path: rel.clone(),
                part: part.to_string_lossy().into_owned(),
                id: file_id(&output).unwrap_or(None),
                done: None,
            });
            save_journal(store, &journal)?;
            copy_into(&src, &mut output).map_err(failed)?;
            let part = new_base.join(part);
            let unlinked = publish(&part, &dest, |from, to| fs::hard_link(from, to));
            let unlinked = unlinked.map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => already_there(&dest),
                _ => format!("cannot create {}: {e}", dest.display()),
            })?;
            // Its new name too: NTFS keeps no order between two drives.
            output.sync_all().map_err(failed)?;
            drop(output);
            if let Some(mut output) = unlinked {
                if let Some(file) = journal.created.iter_mut().flatten().last() {
                    file.id = file_id(&output).unwrap_or(None);
                }
                save_journal(store, &journal)?;
                copy_into(&part, &mut output).map_err(failed)?;
            }
            let _ = fs::remove_file(&part);
            if let Some(file) = journal.created.iter_mut().flatten().last() {
                file.done = stamp_at(&dest).zip(original);
            }
            journal.copied.push(rel.clone());
        }
        Ok(())
    })();
    if let Err(e) = copy_result {
        cleanup_destination(&journal);
        let _ = store.clear_relocation_journal();
        return Err(e);
    }

    if let Some(source) = verify {
        let checked = verification::verify_torrent(source.bytes, new_base, source.selected)
            .and_then(|r| {
                safe_to_open(&r, &padding, new_base)?;
                compare_unchecked(&r, old_base, new_base)?;
                let lost = source.lost(&r, old_base)?;
                Ok((r, lost))
            });
        match checked {
            Ok((_, 0)) => {}
            Ok((report, lost)) => {
                let what = if lost == report.damaged_or_missing_pieces() {
                    report.summary()
                } else {
                    format!("{lost} of the downloaded pieces do not match, Force recheck gets them again")
                };
                let msg =
                    format!("destination verification failed: {what}. Original files were kept.");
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
        journal.leftovers = leftovers(source, old_base, journal.own_folder());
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

/// Make the names in `dir` survive a power cut. Windows has no such call in std;
/// there this relies on NTFS keeping its own log in order.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    use io::ErrorKind::{InvalidInput, NotFound, Unsupported};
    match fs::File::open(dir).and_then(|d| d.sync_all()) {
        // Some shares cannot sync a folder; a copy that is gone keeps its original.
        Err(e) if matches!(e.kind(), InvalidInput | NotFound | Unsupported) => Ok(()),
        done => done,
    }
}

#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Everything that says where the files are now is on disk before an original goes.
fn sync_move(store: &Store, journal: &RelocationJournal) -> io::Result<()> {
    let new_base = Path::new(&journal.new_base);
    let made = journal.created_dirs.iter().map(PathBuf::from);
    let files = journal.copied.iter().map(|rel| new_base.join(rel));
    let parents = made
        .chain(files)
        .filter_map(|p| p.parent().map(Path::to_path_buf));
    for dir in parents.collect::<HashSet<_>>() {
        sync_dir(&dir)?;
    }
    store.sync_dirs()
}

/// Mark the relocation committed (the engine now points at the new folder),
/// then remove the originals and the journal.
static FAIL_JOURNAL_CLEAR: Mutex<Option<String>> = Mutex::new(None);

/// Test hook: force journal clearing to fail for one relocation, keyed by
/// `"{job_id}@{old_base}"` (or clear the hook with `None`), so the
/// committed-but-cleanup-failed path is testable without leaking into
/// parallel tests that reuse job ids.
#[doc(hidden)]
pub fn fail_journal_clear_for_test(key: Option<String>) {
    *FAIL_JOURNAL_CLEAR.lock().unwrap_or_else(|e| e.into_inner()) = key;
}

pub fn commit_and_cleanup(store: &Store, mut journal: RelocationJournal) -> Result<(), String> {
    journal.phase = RelocationPhase::Committed;
    save_journal(store, &journal)?;
    // Only files actually copied (selected content) are removed from the old
    // location; unselected files there are left untouched.
    sync_move(store, &journal)
        .map_err(|e| format!("the old files were kept until the next start: {e}"))?;
    // Another torrent may still want those, or already write to them.
    if !journal.leftovers.is_empty() && originals_in_use(store, &journal).unwrap_or(true) {
        journal.leftovers.clear();
    }
    let left = cleanup_originals(&journal);
    let forced = FAIL_JOURNAL_CLEAR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(format!("{}@{}", journal.job_id, journal.old_base).as_str());
    if forced {
        return Err("relocation finished but journal cleanup failed: forced by test".to_owned());
    }
    store
        .clear_relocation_journal()
        .map_err(|e| format!("relocation finished but journal cleanup failed: {e}"))?;
    left.map_or(Ok(()), |left| {
        Err(format!("the files were moved, but {left}"))
    })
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

/// Whether a saved torrent uses the old files: the moved one may have been
/// pointed back at them since, or another one at them. Unknown counts as yes.
fn originals_in_use(store: &Store, journal: &RelocationJournal) -> Result<bool, StoreError> {
    let at = |path: &Path| match fs::canonicalize(path) {
        Ok(path) => Ok(Some(normalize_path(&path))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let leftovers = journal.leftovers.iter().map(|(rel, _)| rel);
    let files = journal.copied.iter().chain(leftovers);
    let originals = files.map(|rel| at(&Path::new(&journal.old_base).join(rel)));
    let Ok(originals) = originals.collect::<io::Result<HashSet<_>>>() else {
        return Ok(true);
    };
    for id in store.list_resumes()? {
        if id == journal.job_id {
            if !resume_uses_new_location(store, journal) {
                return Ok(true);
            }
            continue;
        }
        let theirs = crate::engine::saved_files(store, &id);
        let uses =
            |file: &PathBuf| at(file).map_or(true, |f| f.is_some() && originals.contains(&f));
        if theirs.is_none_or(|files| files.iter().any(uses)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Recover an interrupted relocation after restart.
/// - Copying/Verified: delete partial destination files; originals stay put.
/// - Committing: finish the move if the saved resume already points at the
///   new folder, otherwise roll the destination back.
/// - Committed: finish deleting originals (the engine already moved), unless a
///   torrent uses them now.
pub fn recover_pending(store: &Store) -> Result<Option<String>, StoreError> {
    let Some(journal) = store.load_relocation_journal()? else {
        return Ok(None);
    };
    let also = |left: Option<String>| left.map_or(String::new(), |left| format!("; {left}"));
    let committed = match journal.phase {
        RelocationPhase::Copying | RelocationPhase::Verified => false,
        RelocationPhase::Committing => resume_uses_new_location(store, &journal),
        RelocationPhase::Committed => true,
    };
    let note = if !committed {
        format!(
            "rolled back interrupted move of job {} (original location kept){}",
            journal.job_id,
            also(cleanup_destination(&journal))
        )
    } else if originals_in_use(store, &journal)? {
        format!(
            "kept the old files of job {} in {}: a torrent may use them now",
            journal.job_id, journal.old_base
        )
    } else {
        sync_move(store, &journal)?;
        format!(
            "finished cleaning old files for job {}{}",
            journal.job_id,
            also(cleanup_originals(&journal))
        )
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
    fn publishing_never_replaces_also_without_hard_links() {
        let dir = std::env::temp_dir().join(format!("pt-publish-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (part, dest, theirs) = (dir.join("part"), dir.join("dest"), dir.join("theirs"));
        fs::write(&part, b"new").unwrap();
        fs::write(&theirs, b"theirs").unwrap();
        let none = |_: &Path, _: &Path| Err(io::ErrorKind::Unsupported.into());
        for taken in [
            publish(&part, &theirs, |from, to| fs::hard_link(from, to)),
            publish(&part, &theirs, none),
        ] {
            assert_eq!(taken.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
        }
        let mut file = publish(&part, &dest, none).unwrap().expect("a new file");
        copy_into(&part, &mut file).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_must_have_what_the_original_has() {
        let dir = std::env::temp_dir().join(format!("pt-lost-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (old, new) = (dir.join("old"), dir.join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        let whole = [[1u8; 16384], [2u8; 16384]].concat();
        let mut bytes =
            b"d4:infod6:lengthi32768e4:name1:f12:piece lengthi16384e6:pieces40:".to_vec();
        for piece in whole.chunks(16384) {
            bytes.extend(verification::sha1(piece));
        }
        bytes.extend(b"ee");
        let half = [[1u8; 16384], [0u8; 16384]].concat();
        let lost = |original: &[u8], copy: &[u8], had: Option<&[bool]>| {
            fs::write(old.join("f"), original).unwrap();
            fs::write(new.join("f"), copy).unwrap();
            let report = verification::verify_torrent(&bytes, &new, None).unwrap();
            let source = VerifySource {
                bytes: &bytes,
                selected: None,
                kept: &[],
                had,
            };
            source.lost(&report, &old).unwrap()
        };
        assert_eq!(lost(&whole, &whole, Some(&[])), 0);
        assert_eq!(lost(&half, &half, Some(&[true, false])), 0);
        assert_eq!(lost(&half, &half, Some(&[])), 0);
        assert_eq!(lost(&half, &half, Some(&[true, true])), 1);
        assert_eq!(lost(&half, &half, None), 1, "it has to be complete");
        assert_eq!(lost(&whole, &half, Some(&[])), 1, "the copy went wrong");
        assert_eq!(lost(&whole, &half, Some(&[true, false])), 1);

        // Nobody knows what an original held that cannot be read now.
        fs::write(new.join("f"), &half).unwrap();
        let report = verification::verify_torrent(&bytes, &new, None).unwrap();
        let source = VerifySource {
            bytes: &bytes,
            selected: None,
            kept: &[],
            had: Some(&[]),
        };
        fs::remove_file(old.join("f")).unwrap();
        source.lost(&report, &old).unwrap_err();
        // A folder cannot be read as a file.
        fs::create_dir(old.join("f")).unwrap();
        source.lost(&report, &old).unwrap_err();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_paths_must_stay_inside() {
        assert!(safe_relative("a/b.mkv").is_ok());
        assert!(safe_relative("../escape").is_err());
        assert!(safe_relative("/abs").is_err());
        // A drive prefix only exists on Windows; elsewhere "C:" is a plain name.
        #[cfg(windows)]
        assert!(safe_relative("C:/abs").is_err());
        assert!(safe_relative("").is_err());
    }
}
