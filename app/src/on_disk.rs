//! Episodes the user already has on disk (PT-10). The folders the user chose are
//! only read: no file is moved, renamed or changed. Matches count once the user
//! saves them; unclear ones start unticked.
//!
//! A confirmed episode stays counted when its file disappears, because a file
//! deleted outside the app never starts a new download by itself.

use crate::commands::CmdError;
use crate::history::is_video_file;
use crate::release;
use crate::series::{episode_key, Series};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Most video files one scan looks at, and how deep it goes.
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 12;

/// One file that may be an episode of a followed show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub path: String,
    pub series_id: String,
    pub series_title: String,
    pub keys: Vec<String>,
    /// The file name says show and episode without doubt.
    pub sure: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub matches: Vec<Match>,
    /// Video files that are no episode of a followed show.
    pub unmatched: usize,
    pub problems: Vec<String>,
}

/// One line of the review list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub found: Match,
    pub ticked: bool,
    /// Confirmed before and not there now.
    pub gone: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Confirmed {
    pub path: String,
    pub series_id: String,
    pub keys: Vec<String>,
}

/// What is saved: the folders and the user's answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnDisk {
    pub folders: Vec<String>,
    pub confirmed: Vec<Confirmed>,
    /// Files the user said are not these episodes.
    pub declined: BTreeSet<String>,
}

pub fn load(store: &Store) -> Result<OnDisk, CmdError> {
    Ok(store.load_on_disk()?)
}

pub fn folders(store: &Store) -> Result<Vec<String>, CmdError> {
    Ok(load(store)?.folders)
}

pub fn add_folder(store: &Store, dir: &str) -> Result<(), CmdError> {
    let dir = dir.trim();
    let path = Path::new(dir);
    if !path.is_absolute() || !path.is_dir() {
        return Err(CmdError::new("invalid", format!("folder not found: {dir}")));
    }
    let mut saved = load(store)?;
    if !saved.folders.iter().any(|f| Path::new(f) == path) {
        saved.folders.push(dir.to_owned());
        store.save_on_disk(&saved)?;
    }
    Ok(())
}

/// Stop looking in `dir` and forget what was confirmed there.
pub fn remove_folder(store: &Store, dir: &str) -> Result<(), CmdError> {
    let mut saved = load(store)?;
    saved.folders.retain(|f| f != dir);
    let folders = saved.folders.clone();
    let dropped = |path: &str| {
        Path::new(path).starts_with(dir) && !folders.iter().any(|f| Path::new(path).starts_with(f))
    };
    saved.confirmed.retain(|c| !dropped(&c.path));
    saved.declined.retain(|p| !dropped(p));
    store.save_on_disk(&saved)?;
    apply(store, &saved)
}

/// Scan the saved folders and build the review list.
pub fn review(store: &Store) -> Result<(Vec<Row>, Report), CmdError> {
    let saved = load(store)?;
    let shows = store.load_series()?;
    let report = scan(&saved.folders, &shows);
    Ok((rows(&saved, &shows, &report), report))
}

/// The review list of a scan, with what was answered before. Reads the disk.
pub fn rows(saved: &OnDisk, shows: &[Series], report: &Report) -> Vec<Row> {
    let same = |c: &Confirmed, m: &Match| {
        c.path == m.path && c.series_id == m.series_id && c.keys == m.keys
    };
    let answered: BTreeSet<&str> = saved.confirmed.iter().map(|c| c.path.as_str()).collect();
    let mut out: Vec<Row> = report
        .matches
        .iter()
        .map(|m| {
            let ticked = if answered.contains(m.path.as_str()) {
                saved.confirmed.iter().any(|c| same(c, m))
            } else {
                m.sure && !saved.declined.contains(&m.path)
            };
            Row {
                found: m.clone(),
                ticked,
                gone: false,
            }
        })
        .collect();
    for c in &saved.confirmed {
        if report.matches.iter().any(|m| same(c, m)) {
            continue;
        }
        let Some(show) = shows.iter().find(|s| s.id == c.series_id) else {
            continue;
        };
        out.push(Row {
            found: Match {
                path: c.path.clone(),
                series_id: c.series_id.clone(),
                series_title: show.title.clone(),
                keys: c.keys.clone(),
                sure: false,
            },
            ticked: true,
            gone: !Path::new(&c.path).is_file(),
        });
    }
    out
}

/// Save the answers to a review list; files not on it keep their old answer.
pub fn confirm(store: &Store, answers: &[(Match, bool)]) -> Result<(), CmdError> {
    let mut saved = load(store)?;
    let listed: BTreeSet<&str> = answers.iter().map(|(m, _)| m.path.as_str()).collect();
    saved
        .confirmed
        .retain(|c| !listed.contains(c.path.as_str()));
    for path in &listed {
        saved.declined.insert((*path).to_owned());
    }
    for (m, _) in answers.iter().filter(|(_, ticked)| *ticked) {
        saved.declined.remove(&m.path);
        saved.confirmed.push(Confirmed {
            path: m.path.clone(),
            series_id: m.series_id.clone(),
            keys: m.keys.clone(),
        });
    }
    store.save_on_disk(&saved)?;
    apply(store, &saved)
}

/// Give every show the episodes of the saved list again, after the shows were
/// replaced.
pub fn reapply(store: &Store) -> Result<(), CmdError> {
    apply(store, &load(store)?)
}

/// Give every show the episodes its confirmed files hold.
fn apply(store: &Store, saved: &OnDisk) -> Result<(), CmdError> {
    let mut held: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for c in &saved.confirmed {
        held.entry(&c.series_id)
            .or_default()
            .extend(c.keys.iter().cloned());
    }
    for mut series in store.load_series()? {
        let keys = held.remove(series.id.as_str()).unwrap_or_default();
        if series.on_disk != keys {
            series.on_disk = keys;
            store.upsert_series(&series)?;
        }
    }
    Ok(())
}

/// Look through `folders` for episodes of `shows`. Reads only.
pub fn scan(folders: &[String], shows: &[Series]) -> Report {
    let mut report = Report::default();
    let mut files = BTreeMap::new();
    for folder in folders {
        walk(
            Path::new(folder),
            Path::new(folder),
            0,
            &mut files,
            &mut report,
        );
    }
    let names: Vec<Vec<String>> = shows
        .iter()
        .map(|s| {
            std::iter::once(&s.title)
                .chain(&s.aliases)
                .map(|n| plain(n))
                .filter(|n| !n.is_empty())
                .collect()
        })
        .collect();
    for (path, root) in files {
        let found = matches_of(&path, &root, shows, &names);
        if found.is_empty() {
            report.unmatched += 1;
        }
        report.matches.extend(found);
    }
    report
}

/// Collect video files under `dir`, each with the chosen folder it is in. Links
/// to folders are not followed, so no loop is walked.
fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    files: &mut BTreeMap<PathBuf, PathBuf>,
    report: &mut Report,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            report
                .problems
                .push(format!("cannot read {}: {e}", dir.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if depth < MAX_DEPTH {
                walk(root, &path, depth + 1, files, report);
            }
        } else if is_video_file(&path) && path.is_file() {
            if files.len() >= MAX_FILES {
                let full = format!("stopped after {MAX_FILES} video files; choose smaller folders");
                if !report.problems.contains(&full) {
                    report.problems.push(full);
                }
                return;
            }
            files.insert(path, root.to_path_buf());
        }
    }
}

/// Lowercase words only, so that punctuation a file name cannot hold, or writes
/// differently, does not matter.
fn plain(text: &str) -> String {
    let spaced: String = text
        .chars()
        .filter(|c| !matches!(c, '\'' | '`' | '\u{2018}' | '\u{2019}' | '\u{2bc}'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    spaced
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// "12.5": a special between two episodes, which the name parser would read as
/// an ordinary number.
fn is_half_episode(name: &str) -> bool {
    name.split([' ', '_', '[', ']', '(', ')']).any(|word| {
        word.strip_suffix(".5").is_some_and(|number| {
            let number = number.rsplit(['E', 'e']).next().unwrap_or_default();
            number.len() >= 2 && number.bytes().all(|b| b.is_ascii_digit())
        })
    })
}

fn season_folder(name: &str) -> Option<u32> {
    let name = plain(name);
    let number = name
        .strip_prefix("season")
        .or_else(|| name.strip_prefix('s'))?;
    number.trim().parse().ok()
}

/// Seasons the show is known to have.
fn known_seasons(series: &Series) -> BTreeSet<u32> {
    let mut out: BTreeSet<u32> = series
        .episodes
        .keys()
        .chain(&series.skipped_episodes)
        .filter_map(|k| k.strip_prefix('S'))
        .filter_map(|k| k.split(['E', 'P']).next()?.parse().ok())
        .collect();
    out.extend(series.last_episode.and_then(|(s, _)| s));
    out.extend(&series.seasons.only);
    out
}

fn matches_of(path: &Path, root: &Path, shows: &[Series], names: &[Vec<String>]) -> Vec<Match> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if plain(stem).split(' ').any(|w| w == "sample") || is_half_episode(stem) {
        return Vec::new();
    }
    let parsed = release::parse(stem);
    let mut episodes = parsed.season_episodes.clone();
    if episodes.is_empty() {
        match stem.parse::<u32>() {
            Ok(n) if stem.len() <= 3 => episodes.push((None, n)),
            _ => return Vec::new(),
        }
    }
    episodes.sort();
    episodes.dedup();

    // A name that is only a number or an episode marker names no show.
    let title = parsed
        .title
        .as_deref()
        .map(plain)
        .filter(|t| t.chars().any(char::is_alphabetic) && plain(stem) != *t);
    let mut season_hint = None;
    let (candidates, exact) = match &title {
        Some(title) => {
            let find = |fits: &dyn Fn(&str) -> bool| -> Vec<usize> {
                (0..shows.len())
                    .filter(|&i| names[i].iter().any(|n| fits(n)))
                    .collect()
            };
            let exact = find(&|n| n == title);
            if exact.is_empty() {
                let words = format!(" {title} ");
                (find(&|n| words.contains(&format!(" {n} "))), false)
            } else {
                let only = exact.len() == 1;
                (exact, only)
            }
        }
        None => {
            // The folders say which show: the first one that is not a season.
            let folders = path
                .ancestors()
                .skip(1)
                .take_while(|p| p.starts_with(root))
                .filter_map(|p| p.file_name()?.to_str());
            let mut found = Vec::new();
            for folder in folders {
                if let Some(season) = season_folder(folder) {
                    season_hint = Some(season);
                    continue;
                }
                let folder = plain(folder);
                found = (0..shows.len())
                    .filter(|&i| names[i].contains(&folder))
                    .collect();
                break;
            }
            (found, false)
        }
    };

    let mut out = Vec::new();
    for i in candidates {
        let series = &shows[i];
        let numbered = episodes.iter().all(|(s, _)| s.is_some());
        let seasons = known_seasons(series);
        let several = seasons.iter().any(|&s| s > 1);
        // Each way the numbers can be read, and whether that way is certain.
        let readings: Vec<(Option<u32>, bool)> = if numbered {
            vec![(None, exact)]
        } else if season_hint.is_some() {
            vec![(season_hint, false)]
        } else if several {
            // Without a season is the same as season 1, so offered once.
            (!seasons.contains(&1))
                .then_some(None)
                .into_iter()
                .chain(seasons.iter().copied().map(Some))
                .map(|s| (s, false))
                .collect()
        } else {
            vec![(None, exact)]
        };
        for (season, sure) in readings {
            out.push(Match {
                path: path.to_string_lossy().into_owned(),
                series_id: series.id.clone(),
                series_title: series.title.clone(),
                keys: episodes
                    .iter()
                    .map(|&(s, e)| episode_key(s.or(season), e))
                    .collect(),
                sure,
            });
        }
    }
    out
}

/// Tick or untick a line. A file is one thing, so its other readings untick.
pub fn tick(rows: &mut [Row], index: usize, on: bool) {
    let Some(path) = rows.get(index).map(|r| r.found.path.clone()) else {
        return;
    };
    for (i, row) in rows.iter_mut().enumerate() {
        if i == index {
            row.ticked = on;
        } else if on && row.found.path == path {
            row.ticked = false;
        }
    }
}

/// One line over the review list.
pub fn summary(rows: &[Row], unmatched: usize) -> String {
    let files = |n: usize| if n == 1 { "file" } else { "files" };
    let found: BTreeSet<&str> = rows.iter().map(|r| r.found.path.as_str()).collect();
    let mut text = match found.len() {
        0 => "No episodes of your followed shows found".to_owned(),
        n => format!("{n} {} of followed shows", files(n)),
    };
    if unmatched > 0 {
        text.push_str(&format!(
            " · {unmatched} other video {} left alone",
            files(unmatched)
        ));
    }
    text
}
