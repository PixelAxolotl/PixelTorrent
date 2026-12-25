//! The chronological record of what the poll did with releases (PT-06).
//!
//! [`crate::decisions`] keeps only the latest answer per feed item. This keeps
//! every change of answer, with the explanation written at the time, so later
//! edits to a show or rule do not rewrite the past.

use crate::decisions::DecisionRecord;
use serde::{Deserialize, Serialize};

/// Older entries are dropped beyond this.
pub const MAX_ENTRIES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub at: u64,
    #[serde(default)]
    pub feed_id: String,
    #[serde(default)]
    pub key: String,
    pub title: String,
    /// As in [`DecisionRecord::outcome`].
    pub outcome: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub explanation: String,
    /// The followed show or rule that decided. Empty when neither did.
    #[serde(default)]
    pub source: String,
}

impl From<&DecisionRecord> for LogEntry {
    fn from(record: &DecisionRecord) -> Self {
        Self {
            at: record.decided_at,
            feed_id: record.feed_id.clone(),
            key: record.key.clone(),
            title: record.title.clone(),
            outcome: record.outcome.clone(),
            reason: record.reason.clone(),
            explanation: record.explanation.clone(),
            source: record
                .series_title
                .clone()
                .or_else(|| record.rule_name.as_ref().map(|n| format!("Rule: {n}")))
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionLog {
    /// Oldest first.
    #[serde(default)]
    pub entries: Vec<LogEntry>,
}

impl DecisionLog {
    /// Add an entry, unless it repeats the latest one for this release: a
    /// release looked at again every poll is recorded once. Returns whether it
    /// was added.
    pub fn record(&mut self, entry: LogEntry) -> bool {
        let repeats = self
            .entries
            .iter()
            .rev()
            .find(|e| e.feed_id == entry.feed_id && e.key == entry.key && e.title == entry.title)
            .is_some_and(|e| {
                e.outcome == entry.outcome && e.reason == entry.reason && e.source == entry.source
            });
        if repeats {
            return false;
        }
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            self.entries.drain(..self.entries.len() - MAX_ENTRIES);
        }
        true
    }

    /// Newest first, at most `limit`, keeping those of `outcome` (empty: all).
    /// A rule's download counts as a download.
    pub fn newest<'a>(&'a self, outcome: &'a str, limit: usize) -> Vec<&'a LogEntry> {
        self.entries
            .iter()
            .rev()
            .filter(|e| match outcome {
                "" => true,
                "download" => e.outcome == "download" || e.outcome == "rule",
                "skipped" => e.outcome == "skipped" || e.outcome == "not-followed",
                other => e.outcome == other,
            })
            .take(limit)
            .collect()
    }
}
