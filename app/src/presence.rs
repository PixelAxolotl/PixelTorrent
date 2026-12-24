//! Are the files a job had already downloaded still there? By file information
//! only, on one thread per drive so a dead drive delays only its own torrents.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// One job's files to look at, without any lock held.
#[derive(Debug, Clone)]
pub struct Check {
    pub id: String,
    pub generation: u64,
    pub root: PathBuf,
    pub selected: Option<Vec<usize>>,
    pub torrent: Vec<u8>,
    pub progress: Vec<u64>,
    /// Protected files; looked for even when they are not selected.
    pub kept: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct Found {
    /// Downloaded files that are gone or have the wrong length.
    pub missing: Vec<String>,
    /// How many files had been downloaded at all; `None` when unknown.
    pub expected: Option<usize>,
    /// A ticked file is shorter than it will be: not all was downloaded.
    pub short: bool,
}

pub(crate) fn look(check: &Check) -> Found {
    let mut found = Found::default();
    let Ok((_, files)) = crate::reattach::torrent_files(&check.torrent) else {
        return found;
    };
    let mut expected = 0;
    for (i, file) in files.iter().enumerate() {
        let saved = check.progress.get(i).copied().unwrap_or(0);
        let selected = check.selected.as_ref().is_none_or(|s| s.contains(&i));
        // Opened to be read only, so any length will do.
        let read_only = !selected && check.kept.contains(&i);
        if file.padding || saved == 0 || !(selected || read_only) {
            continue;
        }
        expected += 1;
        // Links are followed: a setup that did not change must not be held.
        let there = std::fs::metadata(check.root.join(&file.path)).is_ok_and(|m| {
            found.short |= selected && m.len() < file.len;
            m.is_file()
                && if read_only {
                    true
                } else if saved >= file.len {
                    m.len() == file.len
                } else {
                    m.len() <= file.len
                }
        });
        if !there {
            found.missing.push(file.path.to_string_lossy().into_owned());
        }
    }
    found.expected = Some(expected);
    found
}

/// Runs before each check with the folder to be looked at (tests stall a drive).
pub type Probe = Arc<dyn Fn(&Path) + Send + Sync>;

type Done = (Check, Found);

pub struct Checker {
    workers: HashMap<String, Sender<Check>>,
    send: Sender<Done>,
    done: Receiver<Done>,
    in_flight: HashSet<String>,
    probe: Option<Probe>,
}

impl Default for Checker {
    fn default() -> Self {
        let (send, done) = channel();
        Self {
            workers: HashMap::new(),
            send,
            done,
            in_flight: HashSet::new(),
            probe: None,
        }
    }
}

impl Checker {
    pub fn set_probe(&mut self, probe: Probe) {
        self.probe = Some(probe);
        self.workers.clear();
    }

    /// Never blocks; a job already being checked is not queued twice. `false`
    /// when the check could not be handed over and should be tried again.
    pub fn submit(&mut self, check: Check) -> bool {
        if self.in_flight.contains(&check.id) {
            return true;
        }
        let key = drive_key(&check.root);
        let worker = self.workers.entry(key.clone()).or_insert_with(|| {
            let (send, jobs) = channel::<Check>();
            let results = self.send.clone();
            let probe = self.probe.clone();
            std::thread::spawn(move || {
                for check in jobs {
                    if let Some(probe) = &probe {
                        probe(&check.root);
                    }
                    let found = look(&check);
                    if results.send((check, found)).is_err() {
                        break;
                    }
                }
            });
            send
        });
        let id = check.id.clone();
        let sent = worker.send(check).is_ok();
        if sent {
            self.in_flight.insert(id);
        } else {
            // A thread that is gone: the next try starts a new one.
            self.workers.remove(&key);
        }
        sent
    }

    pub fn drain(&mut self) -> Vec<Done> {
        let done: Vec<_> = self.done.try_iter().collect();
        for (check, _) in &done {
            self.in_flight.remove(&check.id);
        }
        done
    }
}

#[cfg(windows)]
fn drive_key(dir: &Path) -> String {
    // The volume or share: `C:\`, `\\server\share\`.
    let root: PathBuf = dir
        .components()
        .take_while(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        })
        .collect();
    root.to_string_lossy().to_lowercase()
}

#[cfg(not(windows))]
fn drive_key(dir: &Path) -> String {
    drive_key_text(&dir.to_string_lossy())
}

/// Unix drive/share key from path text only (no disk access), compiled and
/// tested on every platform.
pub fn drive_key_text(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["mnt", x, ..] => format!("/mnt/{x}"),
        ["run", "media", u, x, ..] => format!("/run/media/{u}/{x}"),
        ["media", u, x, ..] => format!("/media/{u}/{x}"),
        ["media", x] => format!("/media/{x}"),
        ["Volumes", x, ..] => format!("/Volumes/{x}"),
        _ => "/".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{drive_key, drive_key_text, Check, Checker};

    #[test]
    fn a_check_that_cannot_be_sent_works_on_the_next_try() {
        let check = Check {
            id: "a".to_owned(),
            generation: 1,
            root: std::env::temp_dir(),
            selected: None,
            torrent: Vec::new(),
            progress: Vec::new(),
            kept: Vec::new(),
        };
        let mut checker = Checker::default();
        // A worker whose thread has ended.
        let (dead, _) = std::sync::mpsc::channel();
        checker.workers.insert(drive_key(&check.root), dead);
        assert!(!checker.submit(check.clone()));
        assert!(checker.submit(check));
    }

    #[test]
    fn drive_keys() {
        assert_eq!(drive_key_text("/mnt/x/a"), "/mnt/x");
        assert_eq!(drive_key_text("/media/user/x/a"), "/media/user/x");
        assert_eq!(drive_key_text("/media/x"), "/media/x");
        assert_eq!(drive_key_text("/run/media/user/x/a"), "/run/media/user/x");
        assert_eq!(drive_key_text("/Volumes/x/a"), "/Volumes/x");
        assert_eq!(drive_key_text("/home/u/a"), "/");
        assert_eq!(drive_key_text("/mntother/x"), "/");
    }
}
