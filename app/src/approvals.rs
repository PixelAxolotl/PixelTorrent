//! Releases held until the user says yes or no (PT-28).
//!
//! A rule with "ask me first" turned on puts its matches here instead of
//! downloading them. An answer is kept, so the same release is not asked about
//! again after a refresh.

use crate::commands::CmdError;
use crate::decisions::{self, DecisionRecord};
use crate::following::ItemStatus;
use crate::rules::DownloadRule;
use crate::store::Store;
use serde::{Deserialize, Serialize};

/// Answered entries kept beyond the waiting ones.
const MAX_ANSWERED: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalState {
    /// Waiting for the user.
    #[default]
    Pending,
    /// The next poll downloads it.
    Approved,
    Added,
    Dismissed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// Stable number for the buttons.
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub feed_id: String,
    #[serde(default)]
    pub key: String,
    pub title: String,
    pub link: String,
    #[serde(default)]
    pub rule_id: String,
    #[serde(default)]
    pub rule_name: String,
    /// The followed show that wanted it, if one did.
    #[serde(default)]
    pub series_id: Option<String>,
    #[serde(default)]
    pub series_title: Option<String>,
    #[serde(default)]
    pub held_at: u64,
    #[serde(default)]
    pub state: ApprovalState,
    /// Why the last approved download did not work.
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approvals {
    #[serde(default)]
    pub items: Vec<Approval>,
    #[serde(default)]
    pub last_id: u64,
}

impl Approvals {
    /// The entry for this release: the same feed item, or the same link from
    /// another feed.
    pub fn find(&self, feed_id: &str, key: &str, link: &str) -> Option<&Approval> {
        self.items
            .iter()
            .find(|a| (a.feed_id == feed_id && a.key == key) || a.link == link)
    }

    /// Put a release in the inbox. `None` when it is new there, otherwise the
    /// state it already has; the entry is then left as it is.
    pub fn hold(&mut self, mut approval: Approval) -> Option<ApprovalState> {
        if let Some(known) = self.find(&approval.feed_id, &approval.key, &approval.link) {
            return Some(known.state);
        }
        self.last_id += 1;
        approval.id = self.last_id;
        approval.state = ApprovalState::Pending;
        self.items.push(approval);
        self.trim();
        None
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Approval> {
        self.items.iter_mut().find(|a| a.id == id)
    }

    /// Approve or dismiss one waiting release. False when it is not waiting.
    pub fn answer(&mut self, id: u64, approve: bool) -> bool {
        match self.get_mut(id) {
            Some(a) if a.state == ApprovalState::Pending => {
                a.state = if approve {
                    ApprovalState::Approved
                } else {
                    ApprovalState::Dismissed
                };
                a.error.clear();
                true
            }
            _ => false,
        }
    }

    /// Waiting releases, newest first.
    pub fn pending(&self) -> impl Iterator<Item = &Approval> {
        self.items
            .iter()
            .rev()
            .filter(|a| a.state == ApprovalState::Pending)
    }

    pub fn approved(&self) -> impl Iterator<Item = &Approval> {
        self.items
            .iter()
            .filter(|a| a.state == ApprovalState::Approved)
    }

    fn trim(&mut self) {
        let answered =
            |a: &Approval| matches!(a.state, ApprovalState::Added | ApprovalState::Dismissed);
        let mut extra = self
            .items
            .iter()
            .filter(|a| answered(a))
            .count()
            .saturating_sub(MAX_ANSWERED);
        self.items.retain(|a| {
            let drop = extra > 0 && answered(a);
            extra -= usize::from(drop);
            !drop
        });
    }
}

/// The first enabled "ask me first" rule that matches. A cooling rule still
/// counts: holding back is the safe side. `feed_id` of `None` means the feed is
/// not known, so every such rule applies.
pub fn rule_asking<'a>(
    rules: &'a [DownloadRule],
    feed_id: Option<&str>,
    title: &str,
) -> Option<&'a DownloadRule> {
    rules.iter().find(|r| {
        r.enabled
            && r.require_approval
            && feed_id.is_none_or(|id| r.applies_to(id))
            && !r.is_empty_filter()
            && crate::rules::title_matches_rule(r, title)
    })
}

/// Approve or dismiss one waiting release. A dismissal is recorded here; an
/// approval is recorded by the poll that downloads it. Returns its title.
pub fn answer_release(store: &Store, id: u64, approve: bool, now: u64) -> Result<String, CmdError> {
    let mut inbox = store.load_approvals().map_err(CmdError::from)?;
    if !inbox.answer(id, approve) {
        return Err(CmdError {
            code: "approval_gone".to_owned(),
            message: "That release is not waiting any more.".to_owned(),
        });
    }
    store.save_approvals(&inbox).map_err(CmdError::from)?;
    let Some(item) = inbox.items.iter().find(|a| a.id == id) else {
        return Ok(String::new());
    };
    if !approve {
        let record = DecisionRecord {
            feed_id: item.feed_id.clone(),
            key: item.key.clone(),
            title: item.title.clone(),
            outcome: "skipped".to_owned(),
            action: "ignore".to_owned(),
            reason: "dismissed".to_owned(),
            explanation: decisions::explain_reason("dismissed", &item.title, None, None),
            series_id: item.series_id.clone(),
            series_title: item.series_title.clone(),
            rule_name: Some(item.rule_name.clone()),
            winner_title: None,
            decided_at: now,
        };
        // The answer is saved; failing to note it in the history is not fatal.
        let noted = store.load_decision_log().and_then(|mut log| {
            log.record((&record).into());
            store.save_decision_log(&log)
        });
        if let Err(e) = noted {
            log::warn!("approvals: history: {e}");
        }
        if !record.feed_id.is_empty() {
            let noted = store.load_decisions().and_then(|mut latest| {
                latest.put(record);
                store.save_decisions(&latest)
            });
            if let Err(e) = noted {
                log::warn!("approvals: decisions: {e}");
            }
        }
    }
    Ok(item.title.clone())
}

/// Keep Item Details from promising a download that is waiting for an answer,
/// or was turned down. `record` is the latest decision about this item.
pub fn adjust_status(
    mut status: ItemStatus,
    asking: Option<&DownloadRule>,
    record: Option<&DecisionRecord>,
) -> ItemStatus {
    match record.map(|r| r.reason.as_str()) {
        Some("needs-approval" | "dismissed" | "approved") => {
            status.will_download = false;
            status.text = record.map(|r| r.explanation.clone()).unwrap_or_default();
        }
        _ => {
            if let Some(rule) = asking.filter(|_| status.will_download) {
                status.will_download = false;
                status.text = format!(
                    "Waits for your approval. Matches rule \"{}\", which asks first.",
                    rule.name
                );
            }
        }
    }
    status
}
