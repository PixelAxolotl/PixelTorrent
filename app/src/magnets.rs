//! Several magnet links at once: splitting pasted text into links, judging
//! each one for the review list, and spotting links copied in other programs.

use crate::commands;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

/// Most lines one review takes.
pub const MAX_LINKS: usize = 500;
/// Longer clipboard text is some document, not links.
const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ready,
    /// The torrent is in the list already.
    Listed,
    /// The same torrent as this entry (counted from 1) of the pasted text.
    Repeats(usize),
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub link: String,
    pub name: String,
    pub verdict: Verdict,
}

impl Entry {
    pub fn is_ready(&self) -> bool {
        self.verdict == Verdict::Ready
    }

    /// Why this entry cannot be added; empty when it can.
    pub fn note(&self) -> String {
        match &self.verdict {
            Verdict::Ready => String::new(),
            Verdict::Listed => "Already in your list".to_owned(),
            Verdict::Repeats(first) => format!("Same torrent as number {first}"),
            Verdict::Invalid(why) => format!("Not usable: {why}"),
        }
    }
}

/// What a pasted text holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Review {
    pub entries: Vec<Entry>,
    /// Entries past `MAX_LINKS`, which are not looked at.
    pub left_out: usize,
}

impl Review {
    /// "3 can be added · 1 already in your list · 2 not usable".
    pub fn summary(&self) -> String {
        let count = |wanted: fn(&Verdict) -> bool| {
            self.entries.iter().filter(|e| wanted(&e.verdict)).count()
        };
        let counts = [
            (count(|v| *v == Verdict::Ready), "can be added"),
            (count(|v| *v == Verdict::Listed), "already in your list"),
            (count(|v| matches!(v, Verdict::Repeats(_))), "repeated"),
            (count(|v| matches!(v, Verdict::Invalid(_))), "not usable"),
        ];
        let mut parts: Vec<String> = counts
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, what)| format!("{n} {what}"))
            .collect();
        if self.left_out > 0 {
            parts.push(format!(
                "{} left out, at most {MAX_LINKS} fit at once",
                self.left_out
            ));
        }
        parts.join(" · ")
    }
}

/// One entry per line. A line with several links is split before each of
/// them: the one-line add box turns pasted line breaks into spaces.
pub fn split_links(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut starts: Vec<usize> = line
            .char_indices()
            .map(|(at, _)| at)
            .filter(|at| commands::is_magnet_link(&line[*at..]))
            .collect();
        if starts.first() != Some(&0) {
            starts.insert(0, 0);
        }
        starts.push(line.len());
        for pair in starts.windows(2) {
            let part = line[pair[0]..pair[1]]
                .trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | ','));
            if !part.is_empty() {
                out.push(part.to_owned());
            }
        }
    }
    out
}

/// Judge every entry of `text`. `listed` tells whether a torrent id is in the
/// list already.
pub fn review(text: &str, listed: impl Fn(&str) -> bool) -> Review {
    let mut links = split_links(text);
    let left_out = links.len().saturating_sub(MAX_LINKS);
    links.truncate(MAX_LINKS);
    let mut first_at: HashMap<String, usize> = HashMap::new();
    let entries = links
        .into_iter()
        .enumerate()
        .map(|(at, link)| match commands::decode_magnet(&link) {
            Err(e) => Entry {
                name: link.chars().take(120).collect(),
                verdict: Verdict::Invalid(e.message),
                link,
            },
            Ok((id, name)) => {
                let name = name.filter(|n| !n.trim().is_empty());
                let verdict = match first_at.get(&id) {
                    _ if listed(&id) => Verdict::Listed,
                    Some(first) => Verdict::Repeats(first + 1),
                    None => Verdict::Ready,
                };
                first_at.entry(id.clone()).or_insert(at);
                Entry {
                    name: name.unwrap_or(id),
                    verdict,
                    link,
                }
            }
        })
        .collect();
    Review { entries, left_out }
}

/// The usable links in copied text, by torrent id. Empty unless the text is
/// nothing but magnet links: a page that mentions one is not an offer.
fn copied_links(text: &str) -> Vec<(String, String)> {
    let lines = || text.lines().map(str::trim).filter(|l| !l.is_empty());
    if text.len() > MAX_CLIPBOARD_BYTES || !lines().all(commands::is_magnet_link) {
        return Vec::new();
    }
    split_links(text)
        .into_iter()
        .take(MAX_LINKS)
        .filter_map(|link| {
            let (id, _) = commands::decode_magnet(&link).ok()?;
            Some((id, link))
        })
        .collect()
}

/// Notices newly copied magnet links and hands out each torrent once per run.
/// Keeps no clipboard text, only a hash to see that it changed.
#[derive(Default)]
pub struct ClipboardWatch {
    /// `None` until the first look: what was copied earlier is not new.
    last: Option<u64>,
    offered: HashSet<String>,
}

impl ClipboardWatch {
    /// Not looking for now. What is copied meanwhile is not offered later.
    pub fn pause(&mut self) {
        self.last = None;
    }

    /// The clipboard holds `text` (empty when it is no text). Returns the links
    /// to offer.
    pub fn look(&mut self, text: &str) -> Vec<String> {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        let before = self.last.replace(hash);
        if before.is_none_or(|before| before == hash) {
            return Vec::new();
        }
        copied_links(text)
            .into_iter()
            .filter(|(id, _)| self.offered.insert(id.clone()))
            .map(|(_, link)| link)
            .collect()
    }
}
