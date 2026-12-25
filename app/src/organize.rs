//! Tidy library: put the finished episodes of followed shows into the library
//! folder as `Show/Season 01/Show - S01E02.mkv`.
//!
//! The torrent's own files are only read, so it keeps seeding. An episode gets
//! a second name (hard link) in the library, or a copy where that is not
//! possible; `own_files` keeps torrents from writing to a linked one. Nothing in
//! the library is ever replaced. A copy is made under a staging name and noted
//! in a journal, so that a crash leaves nothing behind; the completion comes
//! again at the next start and finishes the job.

use crate::guarded_storage::{entry, file_id, links, FileId};
use crate::history::{is_video_file, EpisodeHistory, EpisodeRecord};
use crate::library::{self, OrganizeMode, TemplateVars};
use crate::library_folders::{self, LibraryFolders};
use crate::reattach::{resolve, torrent_files};
use crate::release::parse;
use crate::relocation::{copy_into, create_dirs_tracked, publish, stamp_at, sync_dir};
use crate::store::{EpisodeHistoryEntry, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Without a season nobody guesses one: the number may count through all.
const ABSOLUTE_TEMPLATE: &str = "{series}/{series} - {absolute_episode:02}.{ext}";

/// Season (when known) and number.
type Episode = (Option<u32>, u32);

/// A torrent that just finished.
pub struct Finished<'a> {
    pub id: &'a str,
    pub name: &'a str,
    /// Its content folder.
    pub dir: &'a Path,
    /// `None` when it left the list meanwhile.
    pub torrent: Option<&'a [u8]>,
    pub selected: Option<&'a HashSet<usize>>,
}

/// A copy into the library that is not finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    source: String,
    len: u64,
    staging: String,
    dest: String,
    /// The file this copy made at `dest` and still fills, on a drive that has
    /// no hard links.
    filling: Option<Filling>,
    dirs: Vec<String>,
}

/// A type of its own, as JSON cannot tell `Some(None)` from `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Filling {
    /// `None` on a drive that gives files no identity.
    id: FileId,
}

fn episode_of_key(key: &str) -> Option<Episode> {
    match key.strip_prefix('S') {
        Some(rest) => {
            let (season, episode) = rest.split_once('E')?;
            Some((Some(season.parse().ok()?), episode.parse().ok()?))
        }
        None => Some((None, key.strip_prefix('E')?.parse().ok()?)),
    }
}

fn words(text: &str) -> Vec<String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words = words.filter(|w| !w.is_empty());
    words.map(str::to_lowercase).collect()
}

fn stem(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

/// A sample or an extra, by a word in its own name after the show's title or by
/// the folder it is in.
fn is_extra(path: &Path, show: &str) -> bool {
    const EXTRA: &[&str] = &[
        "sample",
        "samples",
        "trailer",
        "trailers",
        "extra",
        "extras",
        "featurette",
        "featurettes",
        "interview",
        "interviews",
        "ncop",
        "nced",
    ];
    let extra = |words: &[String]| words.iter().any(|w| EXTRA.contains(&w.as_str()));
    let (name, title) = (words(&stem(path)), words(show));
    let name = name.strip_prefix(title.as_slice()).unwrap_or(&name);
    let folders = path.parent().into_iter().flat_map(Path::components);
    let mut folders = folders.map(|c| words(&c.as_os_str().to_string_lossy()));
    // Not a longer folder name: that can be the title of the show.
    extra(name) || folders.any(|f| f.len() == 1 && extra(&f))
}

/// Which recorded episodes a file of a batch holds, in order; `None` when that
/// is not sure. A file with several holds neighbours of one season.
fn match_episodes(record: &EpisodeRecord, path: &Path) -> Option<Vec<Episode>> {
    let parsed = parse(&stem(path));
    let title = words(parsed.title.as_deref()?).concat();
    let release = parse(&record.release_title).title.unwrap_or_default();
    let known = [record.series_title.as_str(), release.as_str()];
    if title.is_empty() || !known.iter().any(|k| words(k).concat() == title) {
        return None;
    }
    let mut episodes = match parsed.absolute_ep {
        _ if !parsed.season_episodes.is_empty() => parsed.season_episodes,
        Some(number) => vec![(None, number)],
        None => {
            let episodes = parsed.episodes.iter();
            episodes.map(|e| (parsed.season, *e)).collect()
        }
    };
    episodes.sort_unstable();
    episodes.dedup();
    let neighbours = episodes
        .windows(2)
        .all(|pair| pair[0].0 == pair[1].0 && pair[0].1.checked_add(1) == Some(pair[1].1));
    if episodes.is_empty() || !neighbours {
        return None;
    }
    let recorded = |episode: &Episode| {
        let pack = episode.0.map(crate::series::pack_key);
        let mut keys = record.episode_keys.iter();
        keys.any(|k| Some(k) == pack.as_ref() || episode_of_key(k) == Some(*episode))
    };
    episodes.iter().all(recorded).then_some(episodes)
}

/// Where in the library the file of an episode goes; one with several is named
/// `S01E01-E02`, as media servers read it.
fn place_of(record: &EpisodeRecord, episodes: &[Episode], file: &Path) -> Result<PathBuf, String> {
    let show = match record.series_title.trim() {
        "" => parse(&record.release_title).title,
        title => Some(title.to_owned()),
    };
    let ext = file.extension().map(|e| e.to_string_lossy().into_owned());
    let &[(season, number), ..] = episodes else {
        return Err("no episode".to_owned());
    };
    let vars = TemplateVars {
        series: show,
        season,
        episode: Some(number),
        absolute_episode: Some(number),
        ext,
        ..Default::default()
    };
    let template = match season {
        Some(_) => library::DEFAULT_TEMPLATE,
        None => ABSOLUTE_TEMPLATE,
    };
    let place = library::render_relative_path(template, &vars).map_err(|e| e.to_string())?;
    let Some(&(_, last)) = episodes.get(1..).and_then(<[_]>::last) else {
        return Ok(place);
    };
    let mut name = stem(&place);
    name.push_str(&match season {
        Some(_) => format!("-E{last:02}"),
        None => format!("-{last:02}"),
    });
    if let Some(ext) = place.extension() {
        name = format!("{name}.{}", ext.to_string_lossy());
    }
    Ok(place.with_file_name(name))
}

/// A video, its place in the library, and the show's record it belongs to.
struct Place<'a> {
    video: PathBuf,
    place: PathBuf,
    record: &'a EpisodeRecord,
}

/// The library places of the `videos` of a torrent, and how many have none
/// because it is not sure which episode they are.
fn plan(
    records: &[EpisodeRecord],
    videos: Vec<PathBuf>,
) -> Result<(Vec<Place<'_>>, usize), String> {
    let mut keys: Vec<&String> = records.iter().flat_map(|r| &r.episode_keys).collect();
    keys.sort_unstable();
    keys.dedup();
    let show = records.first().map_or("", |r| r.series_title.as_str());
    let only = videos.len() == 1;
    let videos: Vec<PathBuf> = match only {
        true => videos,
        false => videos.into_iter().filter(|v| !is_extra(v, show)).collect(),
    };
    // One file for one episode needs no telling name.
    if let ([video], [key], Some(record)) = (&videos[..], &keys[..], records.first()) {
        if let Some(episode) = episode_of_key(key) {
            let place = place_of(record, &[episode], video)?;
            let video = video.clone();
            return Ok((
                vec![Place {
                    video,
                    place,
                    record,
                }],
                0,
            ));
        }
    }
    let (mut places, mut unclear) = (Vec::new(), 0);
    for video in videos {
        let found = records
            .iter()
            .find_map(|r| Some((r, match_episodes(r, &video)?)));
        match found {
            Some((record, episodes)) => {
                let place = place_of(record, &episodes, &video)?;
                places.push(Place {
                    video,
                    place,
                    record,
                });
            }
            None => unclear += 1,
        }
    }
    Ok((places, unclear))
}

/// Put the episodes of a finished torrent into the library, when it is on and
/// the torrent is one of a followed show. Returns what to tell the user. Blocks
/// on the disk: call it with no lock held.
pub fn add_finished(store: &Store, done: &Finished) -> Vec<String> {
    let result = add(store, done);
    result.unwrap_or_else(|e| {
        log::error!("library: {} was not added: {e}", done.id);
        vec![format!("{} was not added to the library: {e}", done.name)]
    })
}

fn add(store: &Store, done: &Finished) -> Result<Vec<String>, String> {
    let folders = LibraryFolders::load(store)?;
    let Some(folder) = folders.current.filter(|_| folders.enabled) else {
        return Ok(Vec::new());
    };
    let records = match store.episode_history_load().entry {
        EpisodeHistoryEntry::Loaded(history) => history.records,
        EpisodeHistoryEntry::Missing => Vec::new(),
        EpisodeHistoryEntry::Unreadable(e) => return Err(e.to_string()),
    };
    let mut records: Vec<EpisodeRecord> = records
        .into_iter()
        .filter(|r| r.job_id == done.id)
        .collect();
    if records.is_empty() {
        return Ok(Vec::new());
    }
    // The newest attempt first.
    records.sort_by_key(|r| std::cmp::Reverse(r.added_at));
    let root = PathBuf::from(&folder.path);
    if !root.is_dir() {
        return Err(format!("the folder {} is not there", folder.path));
    }
    library_folders::refuse(store, &[done.dir.into()], &[])?;
    recover(store)?;

    let (_, files) = torrent_files(done.torrent.ok_or("it is no longer in the list")?)?;
    let mut videos = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let ticked = done.selected.is_none_or(|set| set.contains(&i));
        if !ticked || file.padding || !is_video_file(&file.path) {
            continue;
        }
        let there = entry(done.dir, &file.path)?;
        if there.is_none_or(|meta| meta.len() != file.len) {
            return Err(format!("{} is not there or not whole", file.path.display()));
        }
        videos.push(file.path.clone());
    }
    let (places, unclear) = plan(&records, videos)?;
    if !places.is_empty() {
        library_folders::mark_used(store, &folder)?;
    }
    let (mut added, mut notes) = (0, Vec::new());
    let mut there = Vec::new();
    for Place {
        video,
        place,
        record,
    } in places
    {
        match put(store, &done.dir.join(&video), &root, &place, folders.copy) {
            Ok((dest, new)) => {
                added += usize::from(new);
                there.push((record, dest));
            }
            Err(e) => {
                log::error!("library: {}: {e}", video.display());
                notes.push(format!(
                    "{} was not added to the library: {e}",
                    video.display()
                ));
            }
        }
    }
    if let Err(e) = remember(store, &there) {
        log::error!("library: cannot note where {}'s episodes are: {e}", done.id);
    }
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    if added > 0 {
        let episodes = count(added, "episode");
        notes.push(format!("added {episodes} of {} to the library", done.name));
    }
    if unclear > 0 {
        let videos = count(unclear, "video file");
        notes.push(format!(
            "{videos} of {} not added to the library: not sure which episode",
            done.name
        ));
    }
    Ok(notes)
}

/// Note in the episode history where in the library the episodes are.
fn remember(store: &Store, there: &[(&EpisodeRecord, PathBuf)]) -> Result<(), String> {
    if there.is_empty() {
        return Ok(());
    }
    let change = |history: &mut EpisodeHistory| {
        let mut changed = false;
        for (from, dest) in there {
            let path = dest.to_string_lossy().into_owned();
            let row = history
                .records
                .iter_mut()
                .find(|r| r.same_download(from) && r.added_at == from.added_at);
            if let Some(row) = row.filter(|r| !r.library_files.contains(&path)) {
                row.library_files.push(path);
                changed = true;
            }
        }
        changed
    };
    EpisodeHistory::transact_history(store, change)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Whether the same content is at both places already.
fn same(source: &Path, there: &Path) -> bool {
    let regular = fs::symlink_metadata(there).is_ok_and(|m| m.is_file());
    let equal = || -> io::Result<bool> {
        let (mut a, mut b) = (File::open(source)?, File::open(there)?);
        let id = file_id(&a)?;
        if id.is_some() && id == file_id(&b)? {
            return Ok(true);
        }
        let mut left = a.metadata()?.len();
        if left != b.metadata()?.len() {
            return Ok(false);
        }
        let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
        while left > 0 {
            let n = left.min(x.len() as u64) as usize;
            a.read_exact(&mut x[..n])?;
            b.read_exact(&mut y[..n])?;
            if x[..n] != y[..n] {
                return Ok(false);
            }
            left -= n as u64;
        }
        Ok(true)
    };
    regular && equal().unwrap_or(false)
}

/// Where the file is in the library now, and `false` when it was there already.
/// Another file of that name stays, and this one gets ` (2)` behind its name.
/// With `always_copy` it is never a second name of the torrent's file.
fn put(
    store: &Store,
    source: &Path,
    root: &Path,
    place: &Path,
    always_copy: bool,
) -> Result<(PathBuf, bool), String> {
    // A folder in the library can be a link that leads out of it.
    let real = |path: &Path| {
        resolve(path).map_err(|e| format!("cannot tell where {} is: {e}", path.display()))
    };
    let parent = root.join(place);
    let parent = parent.parent().unwrap_or(root);
    if !real(parent)?.starts_with(real(root)?) {
        return Err(format!("{} leads out of the library", parent.display()));
    }
    let taken = |path: &Path| fs::symlink_metadata(path).is_ok();
    // More than once only when something comes there between the look and the link.
    for _ in 0..5 {
        let other = |path: &Path| taken(path) && !same(source, path);
        let planned = library::plan_destination(source, root, place, OrganizeMode::Hardlink, other)
            .map_err(|e| e.to_string())?;
        let dest = planned.destination;
        if taken(&dest) {
            return Ok((dest, false));
        }
        // Inside the library a link is still how the finished copy gets its name.
        let link = |from: &Path, to: &Path| match always_copy && from == source {
            true => Err(io::ErrorKind::Unsupported.into()),
            false => link_counted(from, to),
        };
        match link_or_copy(store, source, &dest, link) {
            Ok(()) => return Ok((dest, true)),
            // Something came there just now: look again.
            Err(_) if taken(&dest) => {}
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "the names for it in {} are taken",
        parent.display()
    ))
}

/// A link that the drive also counts. The count is what keeps a later torrent
/// from writing to the library's file, so without it a copy has to do.
fn link_counted(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    match File::open(to).and_then(|file| links(&file)) {
        Ok(2..) => Ok(()),
        _ => {
            fs::remove_file(to)?;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

fn link_or_copy(
    store: &Store,
    source: &Path,
    dest: &Path,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), String> {
    let parent = dest.parent().unwrap_or(dest);
    let mut dirs = Vec::new();
    let made = create_dirs_tracked(parent, &mut dirs)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))
        // Never replaces; another drive or a drive without links gets a copy.
        .and_then(|()| match link(source, dest) {
            Err(_) if fs::symlink_metadata(dest).is_err() => {
                copy(store, source, dest, &dirs, &link)
            }
            linked => linked.map_err(|e| format!("cannot create {}: {e}", dest.display())),
        });
    match made {
        Ok(()) => {
            let above = dirs.iter().filter_map(|dir| Path::new(dir).parent());
            let mut changed = above.chain([parent]);
            let synced = changed.try_for_each(sync_dir);
            synced.map_err(|e| format!("cannot save {}: {e}", dest.display()))
        }
        Err(e) => {
            remove_empty(&dirs);
            Err(e)
        }
    }
}

fn copy(
    store: &Store,
    source: &Path,
    dest: &Path,
    dirs: &[String],
    link: &impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), String> {
    let text = |p: &Path| {
        let text = p.to_str().map(str::to_owned);
        text.ok_or_else(|| format!("the name of {} cannot be saved", p.display()))
    };
    let failed = |e: io::Error| format!("cannot copy {}: {e}", source.display());
    let before = stamp_at(source).ok_or_else(|| failed(io::ErrorKind::NotFound.into()))?;
    let time = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let name = format!(
        ".pixeltorrent-{}-{}.part",
        std::process::id(),
        time.as_nanos()
    );
    let staging = dest.with_file_name(name);
    let mut journal = Journal {
        source: text(source)?,
        len: before.0,
        staging: text(&staging)?,
        dest: text(dest)?,
        filling: None,
        dirs: dirs.to_vec(),
    };
    let mut output = File::create_new(&staging).map_err(failed)?;
    let save = |journal: &Journal| {
        let saved = store.save_library_journal(Some(journal));
        saved.map_err(|e| format!("cannot save the journal of the copy: {e}"))
    };
    let copied = save(&journal).and_then(|()| {
        copy_into(source, &mut output).map_err(failed)?;
        if stamp_at(source) != Some(before) || stamp_at(&staging).map(|s| s.0) != Some(before.0) {
            return Err(format!("{} changed while it was copied", source.display()));
        }
        if let Some(mut file) = publish(&staging, dest, link).map_err(failed)? {
            let id = file_id(&file).unwrap_or(None);
            journal.filling = Some(Filling { id });
            save(&journal)?;
            copy_into(&staging, &mut file).map_err(failed)?;
        }
        Ok(())
    });
    drop(output);
    if copied.is_ok() {
        let _ = fs::remove_file(&staging);
        journal.filling = None;
        // Else the next start would take the finished file for a half one.
        if let Err(e) = store.save_library_journal(None) {
            log::error!("library: cannot clear the journal: {e}");
        }
    } else if let Some(left) = undo(store, &journal)? {
        log::warn!("library: {left}");
    }
    copied
}

fn remove_empty(dirs: &[String]) {
    // `remove_dir` takes only an empty folder.
    for dir in dirs.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
}

/// Take back what an unfinished copy made, and only that. The returned text
/// names what had to stay.
fn undo(store: &Store, journal: &Journal) -> Result<Option<String>, String> {
    let dest = Path::new(&journal.dest);
    let original = stamp_at(journal.source.as_ref()).is_some_and(|s| s.0 == journal.len);
    let mut left = None;
    if !original {
        // What was copied so far can be the only copy now.
        left = Some(format!(
            "an unfinished copy was left in {}: {} is gone",
            dest.parent().unwrap_or(dest).display(),
            journal.source
        ));
    } else {
        if let Some(Filling { id: made }) = journal.filling {
            let now = File::open(dest).and_then(|f| file_id(&f));
            if made.is_some() && stamp_at(dest).is_some() && now.is_ok_and(|now| now == made) {
                let _ = fs::remove_file(dest);
            }
            if stamp_at(dest).is_some() {
                left = Some(format!("{} may not be whole", dest.display()));
            }
        }
        // Made under a name of its own.
        let _ = fs::remove_file(&journal.staging);
        remove_empty(&journal.dirs);
    }
    store
        .save_library_journal(None)
        .map_err(|e| format!("cannot clear the journal of a copy: {e}"))?;
    Ok(left)
}

/// Clean up after a copy that a crash cut short.
pub fn recover(store: &Store) -> Result<Option<String>, String> {
    let failed = |e: StoreError| format!("the journal of an earlier copy: {e}");
    match store.load_library_journal() {
        Ok(None) => Ok(None),
        Ok(Some(journal)) => undo(store, &journal),
        // It says nothing any more, and must not stop every later copy.
        Err(e @ StoreError::Corrupt { .. }) => {
            store.save_library_journal(None).map_err(failed)?;
            Ok(Some(format!(
                "an unfinished copy may be left in the library ({e})"
            )))
        }
        Err(e) => Err(failed(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(name: &str) -> (PathBuf, Store, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pt-org-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("lib")).unwrap();
        let store = Store::open(dir.join("store")).unwrap();
        let source = dir.join("a.mkv");
        fs::write(&source, b"episode").unwrap();
        let dest = dir.join("lib/Show/Season 01/a.mkv");
        (dir, store, source, dest)
    }

    fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name());
        entries.map(|n| n.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn copies_where_links_do_not_work_and_leaves_no_staging() {
        // Another drive: only the link inside the library works.
        let (dir, store, source, dest) = world("drive");
        let other_drive = |from: &Path, to: &Path| match from == source {
            true => Err(io::ErrorKind::CrossesDevices.into()),
            false => fs::hard_link(from, to),
        };
        link_or_copy(&store, &source, &dest, other_drive).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"episode");
        assert_eq!(names(dest.parent().unwrap()), ["a.mkv"]);
        // A drive without any links.
        let dest = dest.with_file_name("b.mkv");
        let none = |_: &Path, _: &Path| Err(io::ErrorKind::Unsupported.into());
        link_or_copy(&store, &source, &dest, none).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"episode");
        assert_eq!(names(dest.parent().unwrap()).len(), 2);
        assert!(store.load_library_journal().unwrap().is_none());
        assert_eq!(fs::read(&source).unwrap(), b"episode");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_on_a_drive_without_identities_is_remembered() {
        let (dir, store, source, dest) = world("journal");
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let journal = Journal {
            source: text(&source),
            len: 7,
            staging: text(&dir.join("lib/staging")),
            dest: text(&dest),
            filling: Some(Filling { id: None }),
            dirs: Vec::new(),
        };
        store.save_library_journal(Some(&journal)).unwrap();
        assert_eq!(store.load_library_journal().unwrap(), Some(journal));
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, b"ep").unwrap();
        let said = recover(&store).unwrap().unwrap();
        assert!(said.contains("may not be whole"), "{said}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_comes_during_the_copy_is_not_replaced() {
        let (dir, store, source, dest) = world("race");
        let rival = |from: &Path, to: &Path| match from == source {
            true => Err(io::ErrorKind::CrossesDevices.into()),
            false => {
                fs::write(to, b"theirs")?;
                fs::hard_link(from, to)
            }
        };
        link_or_copy(&store, &source, &dest, rival).unwrap_err();
        assert_eq!(fs::read(&dest).unwrap(), b"theirs");
        assert_eq!(names(dest.parent().unwrap()), ["a.mkv"]);
        assert!(store.load_library_journal().unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crash_is_cleaned_up_and_only_what_the_copy_made_goes() {
        let (dir, store, source, dest) = world("crash");
        let folder = dest.parent().unwrap();
        fs::create_dir_all(folder).unwrap();
        let staging = folder.join(".pixeltorrent-1.part");
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let mut journal = Journal {
            source: text(&source),
            len: 7,
            staging: text(&staging),
            dest: text(&dest),
            filling: None,
            dirs: vec![text(&dir.join("lib/Show")), text(folder)],
        };
        let crash = |journal: &Journal| {
            fs::write(&staging, b"epi").unwrap();
            fs::write(&dest, b"ep").unwrap();
            store.save_library_journal(Some(journal)).unwrap();
        };
        // Not one the copy made.
        crash(&journal);
        assert_eq!(recover(&store).unwrap(), None);
        assert_eq!(names(folder), ["a.mkv"]);
        // One it filled, but another file is there now.
        journal.filling = Some(Filling { id: Some((1, 1)) });
        crash(&journal);
        assert!(recover(&store).unwrap().is_some());
        assert_eq!(names(folder), ["a.mkv"]);
        // The original is gone: the copy can be all that is left.
        let id = file_id(&File::open(&dest).unwrap()).unwrap();
        journal.filling = Some(Filling { id });
        crash(&journal);
        fs::rename(&source, dir.join("b.mkv")).unwrap();
        assert!(recover(&store).unwrap().is_some());
        assert_eq!(names(folder).len(), 2);
        fs::rename(dir.join("b.mkv"), &source).unwrap();
        // The half file itself, with the folders made for it.
        crash(&journal);
        assert_eq!(recover(&store).unwrap(), None);
        assert!(names(&dir.join("lib")).is_empty());
        assert!(store.load_library_journal().unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
