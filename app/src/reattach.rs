//! "Locate files…" and "Download again": check what is in a folder and open the
//! torrent over it. Runs off the engine lock and writes nothing itself.

use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::commands::CmdError;
use crate::engine::{folder_clash, Backend, Checked, Engine, OtherFolder, Placement, Removed};
use crate::guarded_storage::{entry, file_id, folder_id, read_at, Expect, FileId};
use crate::history::{video_file_paths, EpisodeHistory};
use crate::lockcheck::{self, Lock, Tracked};
use crate::rss::RealHttp;
use crate::store::ContentLayout;
use crate::store::Store;
use crate::verification::{verify_with, PieceOutcome};

#[derive(Debug, Clone, Copy)]
pub enum Action<'a> {
    Locate(&'a Path),
    DownloadAgain,
}

/// `canonicalize` without the Windows `\\?\` prefix, which would end up in the
/// saved location and on screen.
pub fn real_path(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path).map(plain)
}

#[cfg(windows)]
pub(crate) fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(not(windows))]
pub(crate) fn plain(path: PathBuf) -> PathBuf {
    path
}

pub(crate) struct TorrentFile {
    pub path: PathBuf,
    pub len: u64,
    /// Where the file starts in the torrent's piece space.
    pub start: u64,
    pub padding: bool,
}

pub(crate) fn torrent_files(torrent: &[u8]) -> Result<(u64, Vec<TorrentFile>), String> {
    let meta = librqbit::torrent_from_bytes(torrent).map_err(|e| e.to_string())?;
    let info = meta.info.data.validate().map_err(|e| e.to_string())?;
    let files = info
        .iter_file_details_ext()
        .map(|f| TorrentFile {
            path: f.details.filename.to_pathbuf(),
            len: f.details.len,
            start: f.offset,
            padding: f.details.attrs().padding,
        })
        .collect();
    Ok((u64::from(info.info().piece_length), files))
}

/// One existing file, held open: what is judged is what is hashed, and its
/// identity is what the open later has to meet again.
struct Seen {
    file: File,
    len: u64,
    mtime: SystemTime,
    id: FileId,
}

/// File information only; one problem line per file that cannot be used.
fn look(root: &Path, files: &[TorrentFile]) -> Result<Vec<Option<Seen>>, Vec<String>> {
    let mut found = Vec::with_capacity(files.len());
    let mut problems = Vec::new();
    for file in files {
        let seen = if file.padding {
            Ok(None)
        } else {
            entry(root, &file.path).and_then(|there| {
                if there.is_none() {
                    return Ok(None);
                }
                let unreadable = |e: io::Error| format!("cannot be read ({e})");
                let handle = File::open(root.join(&file.path)).map_err(unreadable)?;
                let meta = handle.metadata().map_err(unreadable)?;
                if meta.len() > file.len {
                    return Err("is longer than expected".to_owned());
                }
                Ok(Some(Seen {
                    len: meta.len(),
                    mtime: meta.modified().map_err(unreadable)?,
                    id: file_id(&handle).map_err(unreadable)?,
                    file: handle,
                }))
            })
        };
        match seen {
            Ok(seen) => found.push(seen),
            Err(why) => {
                problems.push(format!("{}: {why}", file.path.display()));
                found.push(None);
            }
        }
    }
    if problems.is_empty() {
        Ok(found)
    } else {
        Err(problems)
    }
}

/// `Ok(false)` when the file is shorter than asked for.
fn read(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<bool> {
    match read_at(file, offset, buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

fn all_zero(seen: &Seen) -> io::Result<bool> {
    let mut buf = [0u8; 65536];
    let mut offset = 0;
    while offset < seen.len {
        let part = &mut buf[..(seen.len - offset).min(65536) as usize];
        if !read(&seen.file, offset, part)? || part.iter().any(|b| *b != 0) {
            return Ok(false);
        }
        offset += part.len() as u64;
    }
    Ok(true)
}

/// What the guarded open may do with every file.
pub struct Classified {
    pub plan: Vec<Expect>,
    /// Bytes of each file that are already good.
    pub good: Vec<u64>,
    /// Files kept as they are though no piece could vouch for all their bytes.
    pub unchecked: Vec<(String, u64)>,
}

/// `Err` names the files that rule the folder out.
pub fn classify(
    torrent: &[u8],
    root: &Path,
    selected: Option<&[usize]>,
    progress: &[u64],
    action: Action,
    old_root: &Path,
) -> Result<Classified, String> {
    let (piece_len, files) = torrent_files(torrent)?;
    let locate = matches!(action, Action::Locate(_));
    let join = |problems: Vec<String>| problems.join("; ");
    let found = look(root, &files).map_err(join)?;
    // Without progress that says anything, every selected file is required.
    let meaningful = progress.iter().any(|p| *p > 0);
    let required = |i: usize| {
        !files[i].padding
            && selected.is_none_or(|s| s.contains(&i))
            && (!meaningful || progress.get(i).copied().unwrap_or(0) > 0)
    };

    if locate {
        let mut problems = Vec::new();
        for (i, file) in files.iter().enumerate() {
            if found[i].is_some() || !required(i) {
                continue;
            }
            let name = file.path.display();
            if old_root != root && old_root.join(&file.path).is_file() {
                problems.push(format!(
                    "{name}: not found (it is still in {})",
                    old_root.display()
                ));
            } else {
                problems.push(format!("{name}: not found"));
            }
        }
        if !problems.is_empty() {
            return Err(join(problems));
        }
    }

    let present: HashSet<usize> = (0..files.len()).filter(|i| found[*i].is_some()).collect();
    let report = verify_with(torrent, Some(&present), |i, _, offset, buf| {
        match found.get(i).and_then(Option::as_ref) {
            Some(seen) => read(&seen.file, offset, buf),
            None => Ok(false),
        }
    })?;
    let verified: HashSet<u64> = report
        .pieces
        .iter()
        .filter(|p| p.outcome == PieceOutcome::Verified)
        .map(|p| u64::from(p.index))
        .collect();

    let starts: Vec<u64> = files.iter().map(|f| f.start).collect();
    let touches = |j: usize, piece: u64| {
        files[j].len > 0
            && starts[j] < (piece + 1) * piece_len
            && starts[j] + files[j].len > piece * piece_len
    };
    // Files that hold nothing, so a piece they share with another file cannot
    // vouch for that file either way: absent, empty or only zeros.
    let mut blank = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let holds_nothing = match &found[i] {
            _ if file.padding => false,
            None => true,
            Some(seen) => all_zero(seen)
                .map_err(|e| format!("{}: cannot be read ({e})", file.path.display()))?,
        };
        if holds_nothing {
            blank.push(i);
        }
    }
    let short: Vec<usize> = (0..files.len())
        .filter(|i| {
            found[*i]
                .as_ref()
                .is_some_and(|seen| seen.len < files[*i].len)
        })
        .collect();

    // In another folder than the saved one nothing says who made a file.
    let elsewhere = locate && !resolve(old_root).is_ok_and(|old| old == root);
    // No byte outside the pieces that match would be lost.
    let zeros_only = |i: usize| -> io::Result<bool> {
        let Some(seen) = &found[i] else {
            return Ok(true);
        };
        let end = starts[i] + seen.len;
        for piece in
            (starts[i] / piece_len..end.div_ceil(piece_len)).filter(|p| !verified.contains(p))
        {
            let (from, to) = (
                starts[i].max(piece * piece_len),
                end.min((piece + 1) * piece_len),
            );
            let mut buf = vec![0; (to - from) as usize];
            if !read(&seen.file, from - starts[i], &mut buf)? || buf.iter().any(|b| *b != 0) {
                return Ok(false);
            }
        }
        Ok(true)
    };

    let mut plan = Vec::with_capacity(files.len());
    let mut good = vec![0u64; files.len()];
    let mut unchecked = Vec::new();
    let mut problems = Vec::new();
    // One file that matches says that this is the torrent's folder.
    let known = (0..files.len()).any(|j| {
        !files[j].padding && !blank.contains(&j) && verified.iter().any(|&p| touches(j, p))
    });
    for (i, file) in files.iter().enumerate() {
        if file.padding {
            plan.push(Expect::Padding);
            continue;
        }
        let Some(&Seen { len, mtime, id, .. }) = found[i].as_ref() else {
            let ticked = selected.is_none_or(|s| s.contains(&i));
            plan.push(if ticked {
                Expect::Absent
            } else {
                Expect::Unwanted
            });
            continue;
        };
        let (mut valid, mut bad, mut excused, mut bad_alone) = (0u64, 0u64, 0u64, false);
        if file.len > 0 {
            for piece in starts[i] / piece_len..=(starts[i] + file.len - 1) / piece_len {
                let bytes = (starts[i] + file.len).min((piece + 1) * piece_len)
                    - starts[i].max(piece * piece_len);
                if verified.contains(&piece) {
                    valid += bytes;
                } else if !blank.iter().any(|&j| j != i && touches(j, piece)) {
                    bad += bytes;
                    bad_alone |= !short.iter().any(|&j| j != i && touches(j, piece));
                } else {
                    excused += bytes;
                }
            }
        }
        let saved = progress.get(i).copied().unwrap_or(0);
        let was_complete = file.len > 0 && saved >= file.len;
        let protected = Expect::Protected { len, mtime, id };
        let writable = Expect::Writable { len, mtime, id };
        // Saved progress proves this is our own unfinished file.
        let unfinished =
            saved > 0 && !was_complete && valid > 0 && valid >= saved.saturating_sub(2 * piece_len);
        if (file.len == 0 && len == 0)
            || (len == file.len
                && (valid > 0 || (known && !blank.contains(&i)))
                && bad == 0
                && !(unfinished && excused > 0))
        {
            good[i] = file.len;
            if excused > 0 {
                unchecked.push((file.path.display().to_string(), excused));
            }
            plan.push(protected);
        } else if unfinished {
            good[i] = valid;
            let ours = !elsewhere
                || zeros_only(i)
                    .map_err(|e| format!("{}: cannot be read ({e})", file.path.display()))?;
            if !ours {
                problems.push(format!(
                    "{}: is unfinished; put it back in {}, or use Download again",
                    file.path.display(),
                    old_root.display()
                ));
            }
            plan.push(writable);
        } else if blank.contains(&i) && (!locate || (!required(i) && !was_complete)) {
            // Locate needs proof for a required file; nothing is not proof.
            plan.push(writable);
        } else {
            let why = if len == file.len && valid == 0 && bad == 0 {
                "cannot be checked because a neighbouring file is missing"
            } else if len == file.len && bad > 0 && !bad_alone {
                "cannot be checked because a neighbouring file is missing or incomplete"
            } else {
                "does not match the torrent"
            };
            problems.push(format!("{}: {why}", file.path.display()));
            plan.push(protected);
        }
    }
    if !problems.is_empty() {
        return Err(join(problems));
    }
    let state = |s: &Vec<Option<Seen>>| -> Vec<Option<(u64, SystemTime, FileId)>> {
        s.iter()
            .map(|seen| seen.as_ref().map(|s| (s.len, s.mtime, s.id)))
            .collect()
    };
    if state(&look(root, &files).map_err(join)?) != state(&found) {
        return Err("the files changed while they were checked; try again".to_owned());
    }
    Ok(Classified {
        plan,
        good,
        unchecked,
    })
}

static SILENT_DRIVES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn silent_drives() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    SILENT_DRIVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Test hook: looking up a path in `dir` does not return, as on a drive that
/// does not answer, until `wake_drive_for_test`.
#[doc(hidden)]
pub fn silence_drive_for_test(dir: PathBuf) {
    silent_drives().push(dir);
}

#[doc(hidden)]
pub fn wake_drive_for_test(dir: &Path) {
    silent_drives().retain(|d| d != dir);
}

pub(crate) fn wait_for_drive(path: &Path) {
    while silent_drives().iter().any(|dir| path.starts_with(dir)) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Where `path` leads, also when its last parts do not exist yet. An error when
/// that cannot be told, for example behind a link whose target is gone.
pub(crate) fn resolve(path: &Path) -> io::Result<PathBuf> {
    use io::ErrorKind::{InvalidFilename, NotFound};
    wait_for_drive(path);
    let known = real_path(path);
    // A name that cannot exist leads nowhere either.
    let absent = |e: &io::Error| matches!(e.kind(), NotFound | InvalidFilename);
    if !known.as_ref().is_err_and(absent) || std::fs::symlink_metadata(path).is_ok() {
        return known;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Ok(resolve(parent)?.join(name)),
        // A drive that is not there holds no file of ours either.
        _ => Ok(path.to_path_buf()),
    }
}

static LOOKUP_LIMIT_MS: AtomicU64 = AtomicU64::new(0);

/// Test hook: how long no path may be answered before Locate gives up; 0 is the
/// normal limit.
#[doc(hidden)]
pub fn set_lookup_limit_for_test(limit: Duration) {
    let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
    LOOKUP_LIMIT_MS.store(ms, Ordering::SeqCst);
}

fn lookup_limit() -> Duration {
    match LOOKUP_LIMIT_MS.load(Ordering::SeqCst) {
        0 => crate::engine::LOOKUP_LIMIT,
        ms => Duration::from_millis(ms),
    }
}

/// `other` with every path resolved; `answered` is called after each of them.
fn resolve_all(other: &OtherFolder, answered: impl Fn()) -> io::Result<OtherFolder> {
    let ask = |path: &Path| {
        let real = resolve(path);
        answered();
        real
    };
    let dir = ask(&other.dir)?;
    let place = |f: &String| Ok(ask(&dir.join(f))?.to_string_lossy().into_owned());
    let files = other.files.as_ref();
    let files = files.map(|list| list.iter().map(place).collect::<io::Result<_>>());
    Ok(OtherFolder {
        files: files.transpose()?,
        dir,
        ..other.clone()
    })
}

/// How many threads ask the disk for one `really_at`. On a drive that does not
/// answer they stay until it does.
const LOOKUP_THREADS: usize = 8;

/// What the threads of one `really_at` share.
struct Lookups {
    others: Vec<OtherFolder>,
    next: AtomicUsize,
    /// Paths answered so far, over all threads.
    answered: AtomicUsize,
    /// The torrents being looked up now, in the order they were begun.
    asking: Mutex<Vec<usize>>,
    given_up: AtomicBool,
}

impl Lookups {
    fn asking(&self) -> std::sync::MutexGuard<'_, Vec<usize>> {
        self.asking.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn work(&self, send: &mpsc::Sender<(usize, io::Result<OtherFolder>)>) {
        while !self.given_up.load(Ordering::Relaxed) {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(other) = self.others.get(i) else {
                return;
            };
            self.asking().push(i);
            let found = resolve_all(other, || {
                self.answered.fetch_add(1, Ordering::Relaxed);
            });
            self.asking().retain(|at| *at != i);
            if send.send((i, found)).is_err() {
                return;
            }
        }
    }
}

/// The torrents with every path resolved. However long it takes in all, it goes
/// on while paths are answered. When none is within the limit, the rest cannot
/// be skipped: one of those folders might be the one chosen, behind a link, so
/// the answer is an error that names one.
fn really_at(others: &[OtherFolder]) -> Result<Vec<OtherFolder>, String> {
    let lookups = Arc::new(Lookups {
        others: others.to_vec(),
        next: AtomicUsize::new(0),
        answered: AtomicUsize::new(0),
        asking: Mutex::default(),
        given_up: AtomicBool::new(false),
    });
    let (send, receive) = mpsc::channel();
    for _ in 0..others.len().min(LOOKUP_THREADS) {
        let (lookups, send) = (lookups.clone(), send.clone());
        let thread = std::thread::Builder::new().spawn(move || lookups.work(&send));
        if let Err(e) = thread {
            log::warn!("reattach: cannot start a lookup: {e}");
        }
    }
    drop(send);
    let found = collect_lookups(&lookups, &receive);
    lookups.given_up.store(true, Ordering::Relaxed);
    found
}

fn collect_lookups(
    lookups: &Lookups,
    receive: &mpsc::Receiver<(usize, io::Result<OtherFolder>)>,
) -> Result<Vec<OtherFolder>, String> {
    let others = &lookups.others;
    let mut found: Vec<Option<OtherFolder>> = vec![None; others.len()];
    let limit = lookup_limit();
    let mut answered = 0;
    let mut since = Instant::now();
    while let Some(missing) = found.iter().position(Option::is_none) {
        match receive.recv_timeout(Duration::from_millis(50)) {
            Ok((i, Ok(real))) => {
                found[i] = Some(real);
                continue;
            }
            Ok((i, Err(e))) => {
                let name = &others[i].name;
                return Err(format!("the files of \"{name}\" cannot be found ({e})"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let name = &others[missing].name;
                return Err(format!("the files of \"{name}\" could not be looked up"));
            }
        }
        let now = lookups.answered.load(Ordering::Relaxed);
        if now != answered {
            answered = now;
            since = Instant::now();
        } else if since.elapsed() > limit {
            let silent = lookups.asking().first().copied().unwrap_or(missing);
            let other = &others[silent];
            return Err(format!(
                "the folder of \"{}\" ({}) does not answer, so it cannot be told whether it overlaps; try again when its drive is back",
                other.name,
                other.dir.display()
            ));
        }
    }
    Ok(found.into_iter().flatten().collect())
}

/// `place` with every link followed, if that can be told. Blocks on the disk for
/// as long as it takes: a late answer is still worth having.
pub(crate) fn really_one(place: &OtherFolder) -> Option<OtherFolder> {
    let found = resolve_all(place, || {});
    let found =
        found.inspect_err(|e| log::warn!("reattach: {} cannot be found: {e}", place.dir.display()));
    found.ok()
}

/// Before a move: wait, with no lock held, until it is known whether a delete
/// that still runs is in the way.
pub(crate) fn settle_deletes<B: Backend>(engine: &Mutex<Engine<B>>, id: &str, new_dir: &str) {
    let until = Instant::now() + crate::engine::LOOKUP_LIMIT * 2;
    while !lock(engine).deletes_known(id, new_dir) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Checked {
    /// The other torrents' paths still lead where they did. Blocks on the disk.
    pub fn recheck_others(&self) -> Result<(), String> {
        if really_at(&self.others)? != self.claims {
            return Err(
                "another torrent's folder changed while the files were checked; try again"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// The folders to try: the chosen one, then the torrent's own inside it.
fn candidates(chosen: PathBuf, place: &Placement) -> Vec<PathBuf> {
    let inside = chosen.join(&place.folder);
    if has_folder(place) && inside.is_dir() {
        vec![chosen, inside]
    } else {
        vec![chosen]
    }
}

fn has_folder(place: &Placement) -> bool {
    !place.folder.is_empty() && place.folder != "."
}

/// Save folder, folder name and layout that lead to exactly `root`, so a
/// restart opens the folder that was checked.
fn saved_as(root: &Path, place: &Placement) -> Result<(String, String, ContentLayout), String> {
    let text = |p: &Path| {
        let text = p.to_str().map(str::to_owned);
        text.ok_or_else(|| format!("the name of {} cannot be saved", p.display()))
    };
    if !has_folder(place) {
        return Ok((text(root)?, place.folder.clone(), place.layout));
    }
    match (root.parent(), root.file_name()) {
        (Some(parent), Some(name)) => Ok((text(parent)?, text(name.as_ref())?, place.layout)),
        // A drive root has no parent: its files are picked one by one.
        _ => Ok((text(root)?, ".".to_owned(), ContentLayout::NoSubfolder)),
    }
}
/// Steps 1 to 4: everything short of opening the torrent. The chosen folder
/// wins when it passes; the reason reported is that of the last one tried.
pub fn check_folder(
    place: &Placement,
    others: &[OtherFolder],
    action: Action,
) -> Result<Checked, String> {
    let old_root = PathBuf::from(crate::engine::content_dir(&place.output_dir, &place.folder));
    let tried = match action {
        Action::Locate(chosen) => {
            let chosen =
                real_path(chosen).map_err(|e| format!("cannot open {}: {e}", chosen.display()))?;
            candidates(chosen, place)
        }
        Action::DownloadAgain => vec![old_root.clone()],
    };
    // Once for all candidates, so that a silent drive is waited for only once.
    let claims = really_at(others)?;
    let mut result = Err("there is no folder to check".to_owned());
    for candidate in tried {
        result = check_candidate(place, others, &claims, action, &old_root, candidate);
        if result.is_ok() {
            break;
        }
    }
    result
}

fn check_candidate(
    place: &Placement,
    others: &[OtherFolder],
    claims: &[OtherFolder],
    action: Action,
    old_root: &Path,
    root: PathBuf,
) -> Result<Checked, String> {
    let (_, files) = torrent_files(&place.torrent)?;
    let names: Vec<String> = files
        .iter()
        .filter(|f| !f.padding)
        .map(|f| f.path.to_string_lossy().into_owned())
        .collect();
    let root = resolve(&root).map_err(|e| format!("cannot open {}: {e}", root.display()))?;
    let (output_dir, folder, layout) = saved_as(&root, place)?;
    let flat = crate::engine::is_flat_layout(layout, &folder, Some(files.len()));
    if let Some(name) = folder_clash(&root, flat, &names, claims) {
        return Err(format!("that folder is also used by \"{name}\""));
    }
    let root_id = folder_id(&root).map_err(|e| format!("cannot open {}: {e}", root.display()))?;
    let found = classify(
        &place.torrent,
        &root,
        place.selected.as_deref(),
        &place.progress,
        action,
        old_root,
    )?;
    let wanted = |i: &usize| place.selected.as_ref().is_none_or(|s| s.contains(i));
    let mut wanted = (0..files.len()).filter(|i| !files[*i].padding && wanted(i));
    let complete = found.unchecked.is_empty() && wanted.all(|i| found.good[i] == files[i].len);
    Ok(Checked {
        complete,
        output_dir,
        folder,
        layout,
        root,
        root_id,
        plan: found.plan,
        files: names,
        progress: found.good,
        unchecked: found.unchecked,
        others: others.to_vec(),
        claims: claims.to_vec(),
    })
}

fn lock<B: Backend>(engine: &Mutex<Engine<B>>) -> Tracked<'_, Engine<B>> {
    lockcheck::lock(Lock::Engine, engine)
}

/// "Locate…" for a torrent, listed or removed. Everything after the torrent is
/// open again (tags, history, the kept copy) can be finished by locating again.
pub fn locate<B: Backend>(
    engine: &Mutex<Engine<B>>,
    backend: &B,
    store: &Mutex<Store>,
    id: &str,
    chosen: &Path,
) -> Result<String, CmdError> {
    locate_as(engine, backend, store, id, chosen, false)
}

fn locate_as<B: Backend>(
    engine: &Mutex<Engine<B>>,
    backend: &B,
    store: &Mutex<Store>,
    id: &str,
    chosen: &Path,
    pause_unfinished: bool,
) -> Result<String, CmdError> {
    let (listed, held, dir) = {
        let engine = lock(engine);
        (
            engine.generation(id),
            engine.is_missing_files(id),
            engine.content_dir(id),
        )
    };
    // The lock is kept until everything is written, so no removal can come
    // between and find its kept copy deleted here.
    let (said, engine) = if listed.is_none() {
        bring_back(engine, backend, store, id, chosen, pause_unfinished)?
    } else if held {
        attach(engine, id, Action::Locate(chosen))?
    } else {
        let real = |p: &Path| real_path(p).unwrap_or_else(|_| p.to_path_buf());
        let (dir, chosen) = (real(&dir), real(chosen));
        if lockcheck::lock(Lock::Store, store).load_kept(id).is_none()
            || (dir != chosen && dir.parent() != Some(&*chosen))
        {
            return Err(CmdError::new(
                "refused",
                format!(
                    "it is in the list and not missing files (in {}); use Set location… to move it",
                    dir.display()
                ),
            ));
        }
        let engine = lock(engine);
        if engine.generation(id) != listed {
            return Err(CmdError::new("refused", "the torrent changed; try again"));
        }
        (format!("Files verified; using {}", dir.display()), engine)
    };
    finish_locate(&engine, store, id).map_err(|e| {
        CmdError::new(
            "unfinished",
            format!("{said}, but {}. Use Locate again to finish", e.message),
        )
    })?;
    Ok(said)
}

/// Locate for a torrent that is on no list: of the removed ones, the first that
/// has its files in `chosen`. Downloads nothing: an unfinished one is paused.
pub fn locate_removed<B: Backend>(
    engine: &Mutex<Engine<B>>,
    backend: &B,
    store: &Mutex<Store>,
    chosen: &Path,
) -> Result<String, CmdError> {
    let root = real_path(chosen)
        .map_err(|e| CmdError::new("refused", format!("cannot open {}: {e}", chosen.display())))?;
    let ids = lockcheck::lock(Lock::Store, store).list_kept();
    let mut failed = None;
    for id in ids {
        let removed = {
            let engine = lock(engine);
            engine.removed(&id).filter(|_| !engine.has_job(&id))
        };
        let Some((removed, torrent)) = removed.and_then(|r| r.torrent().map(|t| (r, t))) else {
            continue;
        };
        let place = lock(engine).removed_placement(&removed, torrent);
        let files = torrent_files(&place.torrent).map_or(Vec::new(), |(_, files)| files);
        let any_in = |dir: &PathBuf| {
            let mut files = files.iter().filter(|f| !f.padding && f.len > 0);
            files.any(|f| dir.join(&f.path).is_file())
        };
        if !candidates(root.clone(), &place).iter().any(any_in) {
            continue;
        }
        let named = |text: &str| format!("{}: {text}", removed.name());
        match locate_as(engine, backend, store, &id, chosen, true) {
            Ok(said) => return Ok(named(&said)),
            Err(e) => {
                let e = CmdError::new(&e.code, named(&e.message));
                if e.code == "unfinished" {
                    return Err(e);
                }
                failed.get_or_insert(e);
            }
        }
    }
    Err(failed.unwrap_or_else(|| {
        let text = format!("no removed torrent has its files in {}", chosen.display());
        CmdError::new("refused", text)
    }))
}

fn finish_locate<B: Backend>(
    engine: &Engine<B>,
    store: &Mutex<Store>,
    id: &str,
) -> Result<(), CmdError> {
    // A tag click holds only the store lock while it rewrites the tags.
    let store = lockcheck::lock(Lock::Store, store);
    if let Some(removed) = engine.removed(id) {
        if !removed.tags.is_empty() {
            let mut tags = store.load_tags()?;
            for name in &removed.tags {
                tags.assign(id, name)
                    .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
            }
            store.save_tags(&tags)?;
        }
    }
    if let Some(group) = engine
        .removed(id)
        .and_then(|removed| removed.group)
        .filter(|name| !name.is_empty())
    {
        // A group that was deleted meanwhile is not an error.
        let mut auto = store.load_automation()?;
        if auto.assign_group(id, &group) {
            store.save_automation(&auto)?;
        }
    }
    if let Some(snapshot) = engine.history_snapshot(id) {
        // The files of every attempt at this torrent were found there, so all
        // its records move, unlike when a running download is moved.
        let dir = &snapshot.content_dir;
        let videos = video_file_paths(dir, &snapshot.files);
        let videos = (!videos.is_empty()).then_some(videos.as_slice());
        EpisodeHistory::note_completion(&store, id, None, Some(&dir.to_string_lossy()), videos)?;
    }
    store.remove_kept(id)?;
    Ok(())
}

/// Locate on a removed torrent: check first, then write it back as held and
/// open it like any reattach.
fn bring_back<'a, B: Backend>(
    engine: &'a Mutex<Engine<B>>,
    backend: &B,
    store: &Mutex<Store>,
    id: &str,
    chosen: &Path,
    pause_unfinished: bool,
) -> Result<(String, Tracked<'a, Engine<B>>), CmdError> {
    lock(engine).refuse_library(chosen)?;
    let busy = lock(engine).begin_action(id)?;
    let (mut removed, torrent) = removed_torrent(engine, backend, store, id)?;
    let (placement, others) = {
        let engine = lock(engine);
        (
            engine.removed_placement(&removed, torrent.clone()),
            engine.other_folders(id),
        )
    };
    let checked = check_folder(&placement, &others, Action::Locate(chosen))
        .map_err(|e| CmdError::new("refused", e))?;
    let mut said = verified(&checked, Action::Locate(chosen));
    if pause_unfinished && !checked.complete && removed.pause() {
        said.push_str(". Not all of it is there, so it is paused");
    }
    checked
        .recheck_others()
        .map_err(|e| CmdError::new("refused", e))?;
    let mut engine = lock(engine);
    engine.restore_held(id, removed, torrent, checked.progress.clone())?;
    let ctx = engine.reattach_context(id, busy)?;
    engine.reattach_commit(&ctx, checked)?;
    Ok((said, engine))
}

/// The kept copy when it is good, else the link the show remembers; either way
/// the torrent must have the job's info hash.
fn removed_torrent<B: Backend>(
    engine: &Mutex<Engine<B>>,
    backend: &B,
    store: &Mutex<Store>,
    id: &str,
) -> Result<(Removed, Vec<u8>), CmdError> {
    let matches = |bytes: &[u8]| {
        librqbit::torrent_from_bytes(bytes).is_ok_and(|m| crate::peersession::names_torrent(&m, id))
    };
    let kept = lock(engine).removed(id);
    if let Some(kept) = kept {
        let torrent = kept
            .torrent()
            .or_else(|| fetch_torrent(backend, id, &kept.magnet()?));
        if let Some(torrent) = torrent.filter(|t| matches(t)) {
            return Ok((kept, torrent));
        }
    }
    let series = lockcheck::lock(Lock::Store, store).load_series()?;
    let link = series
        .iter()
        .flat_map(|s| s.episodes.values())
        .find(|e| e.job_id == id && !e.link.is_empty())
        .map(|e| e.link.clone());
    if let Some(torrent) = link
        .and_then(|link| fetch_torrent(backend, id, &link))
        .filter(|t| matches(t))
    {
        let removed = lock(engine).removed_default(id, torrent.clone())?;
        return Ok((removed, torrent));
    }
    Err(CmdError::new(
        "refused",
        "nothing that was saved can bring this torrent back; add it again",
    ))
}

/// Blocks on the network: no lock is held.
fn fetch_torrent<B: Backend>(backend: &B, id: &str, link: &str) -> Option<Vec<u8>> {
    if crate::commands::is_magnet(link) {
        backend.resolve_files(link).ok()?;
        backend.resolved_torrent_bytes(id)
    } else {
        RealHttp::for_app().ok()?.fetch_torrent(link).ok()
    }
}

fn verified(checked: &Checked, action: Action) -> String {
    let root = checked.root.display();
    let mut said = match action {
        Action::Locate(_) => format!("Files verified; using {root}"),
        Action::DownloadAgain => format!("Downloading the missing files into {root}"),
    };
    for (name, bytes) in &checked.unchecked {
        said.push_str(&format!(". {bytes} bytes of {name} could not be checked"));
    }
    said
}

/// Locate or Download again for a torrent that is in the list.
pub fn reattach<B: Backend>(
    engine: &Mutex<Engine<B>>,
    id: &str,
    action: Action,
) -> Result<String, CmdError> {
    Ok(attach(engine, id, action)?.0)
}

/// `reattach` that hands on the lock it committed under.
fn attach<'a, B: Backend>(
    engine: &'a Mutex<Engine<B>>,
    id: &str,
    action: Action,
) -> Result<(String, Tracked<'a, Engine<B>>), CmdError> {
    if let Action::Locate(chosen) = action {
        lock(engine).refuse_library(chosen)?;
    }
    let ctx = lock(engine).reattach_begin(id)?;
    let checked = check_folder(&ctx.placement, &ctx.others, action)
        .map_err(|e| CmdError::new("refused", e))?;
    let said = verified(&checked, action);
    checked
        .recheck_others()
        .map_err(|e| CmdError::new("refused", e))?;
    let mut engine = lock(engine);
    engine.reattach_commit(&ctx, checked)?;
    Ok((said, engine))
}
