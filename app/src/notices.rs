//! The notification center: recent completions, warnings and errors.

use serde::{Deserialize, Serialize};

pub const MAX_ENTRIES: usize = 100;
/// The same message within this time is one entry, not a new one.
const REPEAT_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Done,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    /// Unix time it last happened.
    pub at: u64,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub read: bool,
}

/// Newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Center {
    pub entries: Vec<Entry>,
    next_id: u64,
}

impl Center {
    /// Add a message. A repeat moves the old entry to the top and leaves it as
    /// read or unread as it was.
    pub fn push(&mut self, now: u64, kind: Kind, title: &str, body: &str) {
        let repeat = self.entries.iter().position(|e| {
            e.kind == kind
                && e.title == title
                && e.body == body
                && now.saturating_sub(e.at) < REPEAT_SECS
        });
        let entry = match repeat {
            Some(at) => {
                let mut entry = self.entries.remove(at);
                entry.at = now;
                entry
            }
            None => {
                self.next_id += 1;
                Entry {
                    id: self.next_id,
                    at: now,
                    kind,
                    title: title.to_owned(),
                    body: body.to_owned(),
                    read: false,
                }
            }
        };
        self.entries.insert(0, entry);
        self.entries.truncate(MAX_ENTRIES);
    }

    pub fn unread(&self) -> usize {
        self.entries.iter().filter(|e| !e.read).count()
    }

    pub fn mark_read(&mut self, id: u64) {
        for entry in self.entries.iter_mut().filter(|e| e.id == id) {
            entry.read = true;
        }
    }

    pub fn mark_all_read(&mut self) {
        self.entries.iter_mut().for_each(|e| e.read = true);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
