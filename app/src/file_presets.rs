//! Files that new torrents leave out: samples, extras and chosen file types.
//! The Add window shows them unticked; torrents added without it (feeds, shows,
//! the watch folder, several links at once) skip them when their files are known.

use crate::peersession::ListedFile;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Everything off until the user turns it on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSkip {
    pub samples: bool,
    pub extras: bool,
    /// Other file types, as typed: "nfo, txt .url".
    pub extensions: String,
}

/// A video this small that is named "sample" is a preview, not the release.
const SAMPLE_MAX_BYTES: u64 = 300 * 1024 * 1024;

const EXTRA_FOLDERS: &[&str] = &[
    "extras",
    "extra",
    "featurettes",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "trailers",
    "bonus",
    "bonus features",
    "menus",
    "creditless",
    "nc",
    "ncs",
    "scans",
];

const VIDEO: &[&str] = &[
    "mkv", "mp4", "avi", "m4v", "mov", "wmv", "ts", "webm", "mpg", "mpeg",
];

impl FileSkip {
    pub fn is_active(&self) -> bool {
        self.samples || self.extras || !self.extension_list().is_empty()
    }

    pub fn extension_list(&self) -> Vec<String> {
        self.extensions
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .map(|e| e.trim_start_matches(['*', '.']).to_lowercase())
            .filter(|e| !e.is_empty())
            .collect()
    }

    /// Whether one file, given by its path inside the torrent, is left out.
    pub fn skips(&self, path: &str, len: u64) -> bool {
        let lower = path.to_lowercase();
        let mut folders: Vec<&str> = lower.split(['/', '\\']).collect();
        let name = folders.pop().unwrap_or_default();
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        if self.extension_list().iter().any(|e| e == ext) {
            return true;
        }
        let words: Vec<&str> = stem
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        if self.samples {
            let folder = folders.iter().any(|f| matches!(*f, "sample" | "samples"));
            let named = [words.first(), words.last()].contains(&Some(&"sample"));
            if folder || (named && VIDEO.contains(&ext) && len < SAMPLE_MAX_BYTES) {
                return true;
            }
        }
        if self.extras {
            let folder = folders.iter().any(|f| EXTRA_FOLDERS.contains(f));
            let trailer = words.len() > 1 && words.last() == Some(&"trailer");
            if folder || trailer || words.iter().any(|w| is_creditless(w)) {
                return true;
            }
        }
        false
    }

    /// Which of `files` are left out. None are when that would leave nothing.
    pub fn skipped(&self, files: &[ListedFile]) -> Vec<bool> {
        let skipped: Vec<bool> = files.iter().map(|f| self.skips(&f.path, f.len)).collect();
        let none_left = files
            .iter()
            .zip(&skipped)
            .all(|(f, skip)| *skip || crate::peersession::is_padding_path(&f.path));
        if none_left {
            vec![false; files.len()]
        } else {
            skipped
        }
    }

    /// The files to download, or `None` when that is all of them.
    pub fn selection(&self, files: &[ListedFile]) -> Option<HashSet<usize>> {
        if !self.is_active() {
            return None;
        }
        let skipped = self.skipped(files);
        skipped.contains(&true).then(|| {
            files
                .iter()
                .zip(skipped)
                .filter(|(_, skip)| !skip)
                .map(|(f, _)| f.index)
                .collect()
        })
    }

    /// Untick the left out files in the Add window.
    pub fn untick(&self, files: &[ListedFile], checked: &mut [bool]) {
        for (tick, skip) in checked.iter_mut().zip(self.skipped(files)) {
            *tick &= !skip;
        }
    }
}

/// "NCOP", "NCED2", "NCOP01v2": anime openings and endings without credits.
fn is_creditless(word: &str) -> bool {
    word.strip_prefix("ncop")
        .or_else(|| word.strip_prefix("nced"))
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| c.is_ascii_digit()))
}
