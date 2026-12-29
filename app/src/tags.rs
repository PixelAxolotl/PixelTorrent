//! User-defined torrent tags persisted in `tags.json`.
//!
//! Tag names are unique case-insensitively; the first spelling wins. A job's
//! tags are keyed by info-hash and dropped when the job is removed while the
//! tag names remain available for later use.

use crate::release::{self, ParsedRelease};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const MAX_TAG_LEN: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tags {
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub by_job: BTreeMap<String, Vec<String>>,
    /// Automatic tagging rules.
    #[serde(default)]
    pub rules: Vec<TagRule>,
    /// Where each automatic feed download came from.
    #[serde(default)]
    pub sources: BTreeMap<String, TagSource>,
    /// "job\nrule" pairs already tagged once, so a tag removed by hand stays
    /// removed.
    #[serde(default)]
    pub applied: BTreeSet<String>,
}

/// Tag every torrent that meets all the conditions set here. Empty and zero
/// mean "any".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagRule {
    pub id: u64,
    pub tag: String,
    pub feed_id: String,
    pub resolution: String,
    pub group: String,
    pub codec: String,
    pub min_mb: u64,
    pub max_mb: u64,
}

/// The feed item a download came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagSource {
    pub feed_id: String,
    pub title: String,
}

impl TagRule {
    fn has_condition(&self) -> bool {
        !self.feed_id.is_empty()
            || !self.resolution.is_empty()
            || !self.group.is_empty()
            || !self.codec.is_empty()
            || self.min_mb > 0
            || self.max_mb > 0
    }

    /// `release` is the feed item's title when known, else the torrent name.
    /// A size of 0 is not known yet and never meets a size condition.
    fn matches(&self, release: &ParsedRelease, feed_id: Option<&str>, size: u64) -> bool {
        let same = |want: &str, got: &Option<String>| {
            want.is_empty() || got.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(want))
        };
        let megabyte = 1024 * 1024;
        (self.feed_id.is_empty() || feed_id == Some(self.feed_id.as_str()))
            && same(&self.resolution, &release.resolution)
            && same(&self.group, &release.group)
            && same(&self.codec, &release.video_codec)
            && (self.min_mb == 0 || (size > 0 && size >= self.min_mb.saturating_mul(megabyte)))
            && (self.max_mb == 0 || (size > 0 && size <= self.max_mb.saturating_mul(megabyte)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagError {
    Empty,
    TooLong,
    ControlChar,
    NoCondition,
    SizeRange,
}

impl fmt::Display for TagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "tag name is empty"),
            Self::TooLong => write!(f, "tag name is longer than {MAX_TAG_LEN} characters"),
            Self::ControlChar => write!(f, "tag name contains control characters"),
            Self::NoCondition => write!(f, "choose at least one condition"),
            Self::SizeRange => write!(f, "the smallest size is above the largest size"),
        }
    }
}

impl std::error::Error for TagError {}

fn validate(raw: &str) -> Result<String, TagError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(TagError::Empty);
    }
    if name.chars().any(char::is_control) {
        return Err(TagError::ControlChar);
    }
    if name.chars().count() > MAX_TAG_LEN {
        return Err(TagError::TooLong);
    }
    Ok(name.to_owned())
}

impl Tags {
    fn find_existing(&self, name: &str) -> Option<String> {
        self.names
            .iter()
            .find(|n| n.eq_ignore_ascii_case(name) || n.to_lowercase() == name.to_lowercase())
            .cloned()
    }

    /// Return the canonical existing tag or add a new one.
    pub fn create(&mut self, raw: &str) -> Result<String, TagError> {
        let name = validate(raw)?;
        if let Some(existing) = self.find_existing(&name) {
            return Ok(existing);
        }
        self.names.push(name.clone());
        self.names.sort_by_key(|n| n.to_lowercase());
        Ok(name)
    }

    pub fn tags_for(&self, job_id: &str) -> Vec<String> {
        self.by_job.get(job_id).cloned().unwrap_or_default()
    }

    /// Create the tag if needed and assign it to `job_id` (idempotent).
    pub fn assign(&mut self, job_id: &str, raw: &str) -> Result<String, TagError> {
        let name = self.create(raw)?;
        let list = self.by_job.entry(job_id.to_owned()).or_default();
        if !list.iter().any(|n| n.to_lowercase() == name.to_lowercase()) {
            list.push(name.clone());
            list.sort_by_key(|n| n.to_lowercase());
        }
        Ok(name)
    }

    /// Toggle a tag on a job; returns whether it is now assigned.
    pub fn toggle(&mut self, job_id: &str, raw: &str) -> Result<(String, bool), TagError> {
        let name = self.create(raw)?;
        let list = self.by_job.entry(job_id.to_owned()).or_default();
        if let Some(pos) = list
            .iter()
            .position(|n| n.to_lowercase() == name.to_lowercase())
        {
            list.remove(pos);
            if list.is_empty() {
                self.by_job.remove(job_id);
            }
            Ok((name, false))
        } else {
            list.push(name.clone());
            list.sort_by_key(|n| n.to_lowercase());
            Ok((name, true))
        }
    }

    pub fn is_assigned(&self, job_id: &str, tag: &str) -> bool {
        let tag: String = tag.chars().flat_map(char::to_lowercase).collect();
        self.by_job.get(job_id).is_some_and(|list| {
            list.iter()
                .any(|n| n.chars().flat_map(char::to_lowercase).eq(tag.chars()))
        })
    }

    /// Remove a tag from a job; returns whether it was assigned.
    pub fn unassign(&mut self, job_id: &str, tag: &str) -> bool {
        let tag = tag.to_lowercase();
        let Some(list) = self.by_job.get_mut(job_id) else {
            return false;
        };
        let before = list.len();
        list.retain(|n| n.to_lowercase() != tag);
        let removed = list.len() != before;
        if list.is_empty() {
            self.by_job.remove(job_id);
        }
        removed
    }

    /// Forget everything about a deleted job; returns whether anything was.
    pub fn remove_job(&mut self, job_id: &str) -> bool {
        let prefix = format!("{job_id}\n");
        let before = self.applied.len();
        self.applied.retain(|k| !k.starts_with(&prefix));
        let source = self.sources.remove(job_id).is_some();
        self.by_job.remove(job_id).is_some() || source || self.applied.len() != before
    }

    /// Save a new rule, creating its tag if needed; returns its id.
    pub fn add_rule(&mut self, mut rule: TagRule) -> Result<u64, TagError> {
        for text in [&mut rule.group, &mut rule.resolution, &mut rule.codec] {
            *text = text.trim().to_owned();
        }
        if !rule.has_condition() {
            return Err(TagError::NoCondition);
        }
        if rule.max_mb > 0 && rule.min_mb > rule.max_mb {
            return Err(TagError::SizeRange);
        }
        rule.tag = self.create(&rule.tag)?;
        rule.id = self.rules.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        let id = rule.id;
        self.rules.push(rule);
        Ok(id)
    }

    /// Delete a rule. Tags it already gave stay.
    pub fn remove_rule(&mut self, id: u64) -> bool {
        let before = self.rules.len();
        self.rules.retain(|r| r.id != id);
        let suffix = format!("\n{id}");
        self.applied.retain(|k| !k.ends_with(&suffix));
        self.rules.len() != before
    }

    pub fn record_source(&mut self, job_id: &str, feed_id: &str, title: &str) {
        self.sources.insert(
            job_id.to_owned(),
            TagSource {
                feed_id: feed_id.to_owned(),
                title: title.to_owned(),
            },
        );
    }

    /// Tag the `(id, name, size)` jobs that newly meet a rule; returns whether
    /// anything changed. Manual tags are untouched and never duplicated.
    pub fn apply_rules<'a>(
        &mut self,
        jobs: impl IntoIterator<Item = (&'a str, &'a str, u64)>,
    ) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let mut due = Vec::new();
        for (id, name, size) in jobs {
            let pending: Vec<&TagRule> = self
                .rules
                .iter()
                .filter(|r| !self.applied.contains(&format!("{id}\n{}", r.id)))
                .collect();
            if pending.is_empty() {
                continue;
            }
            let source = self.sources.get(id);
            let parsed = release::parse(source.map_or(name, |s| s.title.as_str()));
            let feed = source.map(|s| s.feed_id.as_str());
            for rule in pending {
                if rule.matches(&parsed, feed, size) {
                    due.push((id.to_owned(), rule.id, rule.tag.clone()));
                }
            }
        }
        let changed = !due.is_empty();
        for (job, rule, tag) in due {
            // A rule's tag was checked when it was saved.
            if self.assign(&job, &tag).is_ok() {
                self.applied.insert(format!("{job}\n{rule}"));
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_is_case_insensitive_and_keeps_first_spelling() {
        let mut tags = Tags::default();
        assert_eq!(tags.create(" Anime ").unwrap(), "Anime");
        assert_eq!(tags.create("anime").unwrap(), "Anime");
        assert_eq!(tags.names, vec!["Anime"]);
    }

    #[test]
    fn toggle_assigns_and_removes() {
        let mut tags = Tags::default();
        let (name, on) = tags.toggle("hash1", "Keep").unwrap();
        assert_eq!(name, "Keep");
        assert!(on);
        assert!(tags.is_assigned("hash1", "keep"));
        let (_, on) = tags.toggle("hash1", "KEEP").unwrap();
        assert!(!on);
        assert!(tags.tags_for("hash1").is_empty());
        assert!(!tags.by_job.contains_key("hash1"));
        assert_eq!(tags.names, vec!["Keep"]);
    }

    #[test]
    fn validation_rejects_bad_names() {
        let mut tags = Tags::default();
        assert_eq!(tags.create("   "), Err(TagError::Empty));
        assert_eq!(tags.create("a\nb"), Err(TagError::ControlChar));
        assert_eq!(
            tags.create(&"x".repeat(MAX_TAG_LEN + 1)),
            Err(TagError::TooLong)
        );
    }
}
