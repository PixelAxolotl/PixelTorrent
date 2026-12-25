//! Latest automatic decision per feed item (PT-05).
//!
//! The poll worker records what actually happened to each item — added,
//! upgraded, held, skipped or failed — with a plain-language explanation.
//! Item Details reads the stored record so the original reason survives later
//! preference edits. The chronological record is in `decision_log`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub feed_id: String,
    pub key: String,
    pub title: String,
    /// download | waiting | skipped | failed | rule | not-followed
    pub outcome: String,
    /// add | upgrade | hold | ignore | error
    pub action: String,
    /// Raw matcher code, e.g. `wait-preferred` or `video-codec-mismatch`.
    pub reason: String,
    /// Plain-language explanation written when the decision was made.
    pub explanation: String,
    #[serde(default)]
    pub series_id: Option<String>,
    #[serde(default)]
    pub series_title: Option<String>,
    /// The download rule that decided, when no followed show did.
    #[serde(default)]
    pub rule_name: Option<String>,
    /// Winning release title when another release won for the same episode.
    #[serde(default)]
    pub winner_title: Option<String>,
    #[serde(default)]
    pub decided_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decisions {
    #[serde(default)]
    pub items: BTreeMap<String, DecisionRecord>,
}

pub fn record_key(feed_id: &str, key: &str) -> String {
    format!("{feed_id}\x1f{key}")
}

impl Decisions {
    pub fn put(&mut self, record: DecisionRecord) {
        self.items
            .insert(record_key(&record.feed_id, &record.key), record);
    }

    pub fn get(&self, feed_id: &str, key: &str) -> Option<&DecisionRecord> {
        self.items.get(&record_key(feed_id, key))
    }

    /// Drop records whose feed item is no longer in the entry caches, so
    /// `decisions.json` does not grow forever as feeds age out.
    pub fn retain_cached(&mut self, caches: &[(String, Vec<crate::store::CachedEntry>)]) {
        let keep: std::collections::HashSet<String> = caches
            .iter()
            .flat_map(|(feed_id, entries)| {
                entries
                    .iter()
                    .map(move |entry| record_key(feed_id, &entry.key))
            })
            .collect();
        self.items.retain(|key, _| keep.contains(key));
    }
}

/// Plain-language explanation for a matcher reason code.
pub fn explain_reason(
    reason: &str,
    item_title: &str,
    winner_title: Option<&str>,
    series_title: Option<&str>,
) -> String {
    let show = series_title.unwrap_or("this show");
    match reason {
        "new-episode" => format!("Will download: new episode of {show}."),
        "partial-batch" => "Will download: this batch has episodes you do not have yet.".to_owned(),
        "season-pack" => "Will download: full season pack.".to_owned(),
        "better-release" => "Will download: better quality than the episode you have.".to_owned(),
        "replace-hold" => "Will download: this release replaces an earlier hold.".to_owned(),
        "hold-expired" => "Will download: the held release is now eligible.".to_owned(),
        "wait-preferred" => {
            "Waiting: a preferred release may still arrive during the wait window.".to_owned()
        }
        "catch-up" => format!(
            "Waiting: catching up on older episodes of {show}; this one starts when its turn comes."
        ),
        "wait-expired" => {
            "Skipped: the wait window ended and this is not better than what you have.".to_owned()
        }
        "duplicate" => match winner_title.filter(|w| *w != item_title) {
            Some(winner) => format!("Skipped: another release won for this episode: {winner}."),
            None => "Skipped: you already have this episode.".to_owned(),
        },
        "covered-by-pack" => {
            "Skipped: a season pack you already have covers this episode.".to_owned()
        }
        "on-disk" => "Skipped: you already have this episode on disk.".to_owned(),
        "season-covered" => "Skipped: this season is already covered.".to_owned(),
        "already-upgraded" => "Skipped: this episode was already upgraded once.".to_owned(),
        "codec-preference-lost" => {
            "Skipped: the same episode is coming in the show's preferred codec.".to_owned()
        }
        "video-codec-mismatch" => {
            "Skipped: video codec does not match the show's required codec.".to_owned()
        }
        "audio-codec-mismatch" => "Skipped: audio codec does not match the show's rule.".to_owned(),
        "audio-channels-mismatch" => {
            "Skipped: audio channels do not match the show's rule.".to_owned()
        }
        "source-mismatch" => {
            "Skipped: source does not match the show's required source.".to_owned()
        }
        "version-mismatch" => "Skipped: release version does not match the show's rule.".to_owned(),
        "below-min-quality" => "Skipped: below the show's minimum quality.".to_owned(),
        "above-max-resolution" => "Skipped: above the show's maximum resolution.".to_owned(),
        "required-group-mismatch" => {
            "Skipped: not from the show's required release group.".to_owned()
        }
        "avoided-group" => "Skipped: from an avoided release group.".to_owned(),
        "batch-skipped" => "Skipped: batch releases are not accepted for this show.".to_owned(),
        "single-skipped" => "Skipped: this show only accepts batch releases.".to_owned(),
        "you-skipped" => "Skipped: you skipped this episode.".to_owned(),
        "waiting-request" => {
            "Waiting: you chose a release for this episode; it will be downloaded first."
                .to_owned()
        }
        "explicit-choice" => {
            "Skipped: you chose a release for this episode, so it will not be replaced automatically."
                .to_owned()
        }
        "explicit-download" => "Will download: you chose this release.".to_owned(),
        "release-gone" => {
            "Could not download: this release is no longer available (its feed was removed)."
                .to_owned()
        }
        "outside-follow-start" => {
            "Skipped: earlier than where you started following this show.".to_owned()
        }
        "mixed-numbering" => {
            "Skipped: this release uses a different episode numbering scheme than your follow setting."
                .to_owned()
        }
        "season-not-followed" => "Skipped: you do not follow this season.".to_owned(),
        "no-season-number" => {
            "Skipped: the name has no season number, and this follow is limited to certain seasons."
                .to_owned()
        }
        "no-episode" => "Skipped: no episode number found in the title.".to_owned(),
        "title-mismatch" => "Not for this show.".to_owned(),
        "torrent-fetch-failed" => {
            "Could not fetch the torrent for this release; it will be retried.".to_owned()
        }
        "rule" => "Will download: matches a download rule.".to_owned(),
        "needs-approval" => {
            "Waiting: the matching rule asks you to approve it first.".to_owned()
        }
        "approved" => "Downloading: you approved it.".to_owned(),
        "dismissed" => "Skipped: you dismissed it.".to_owned(),
        "rule-cooldown" => {
            "Skipped for now: the matching download rule is cooling down.".to_owned()
        }
        "not-followed" => "Not followed, so it will not download.".to_owned(),
        "no-rule" => "Not followed and no rule matches, so it will not download.".to_owned(),
        other => format!("Skipped: {other}."),
    }
}

/// Outcome label for a matcher action.
pub fn outcome_for_action(action: crate::series::JobAction) -> &'static str {
    match action {
        crate::series::JobAction::Add | crate::series::JobAction::Upgrade => "download",
        crate::series::JobAction::Hold => "waiting",
        crate::series::JobAction::Ignore => "skipped",
    }
}

pub fn action_label(action: crate::series::JobAction) -> &'static str {
    match action {
        crate::series::JobAction::Add => "add",
        crate::series::JobAction::Upgrade => "upgrade",
        crate::series::JobAction::Hold => "hold",
        crate::series::JobAction::Ignore => "ignore",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_map_to_plain_text() {
        assert!(explain_reason("video-codec-mismatch", "x", None, Some("Show")).contains("codec"));
        assert!(explain_reason("wait-preferred", "x", None, Some("Show")).starts_with("Waiting"));
        assert!(explain_reason("duplicate", "mine", Some("other"), None).contains("other"));
        assert!(explain_reason("duplicate", "same", Some("same"), None).contains("already have"));
        assert!(explain_reason("outside-follow-start", "x", None, None).contains("started"));
    }
}
