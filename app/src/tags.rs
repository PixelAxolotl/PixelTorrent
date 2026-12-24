//! User-defined torrent tags persisted in `tags.json`.
//!
//! Tag names are unique case-insensitively; the first spelling wins. A job's
//! tags are keyed by info-hash and dropped when the job is removed while the
//! tag names remain available for later use.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub const MAX_TAG_LEN: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tags {
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub by_job: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagError {
    Empty,
    TooLong,
    ControlChar,
}

impl fmt::Display for TagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "tag name is empty"),
            Self::TooLong => write!(f, "tag name is longer than {MAX_TAG_LEN} characters"),
            Self::ControlChar => write!(f, "tag name contains control characters"),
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
        let tag = tag.to_lowercase();
        self.by_job
            .get(job_id)
            .is_some_and(|list| list.iter().any(|n| n.to_lowercase() == tag))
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

    /// Remove every tag assignment for a deleted job; returns whether any existed.
    pub fn remove_job(&mut self, job_id: &str) -> bool {
        self.by_job.remove(job_id).is_some()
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
