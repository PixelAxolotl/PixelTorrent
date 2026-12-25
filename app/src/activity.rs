//! What happened to a torrent, for the Activity tab. RSS decisions are kept
//! apart in `decisions`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Checking,
    Checked,
    Downloading,
    Queued,
    Paused,
    Resumed,
    Completed,
    Seeding,
    Missing,
    Error,
}

impl Kind {
    /// A lasting state, as opposed to something that happened once.
    fn is_state(self) -> bool {
        !matches!(
            self,
            Kind::Added | Kind::Checked | Kind::Resumed | Kind::Completed
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Added => "Added",
            Kind::Checking => "Checking files",
            Kind::Checked => "Files checked",
            Kind::Downloading => "Downloading",
            Kind::Queued => "Waiting in the queue",
            Kind::Paused => "Paused",
            Kind::Resumed => "Resumed",
            Kind::Completed => "Completed",
            Kind::Seeding => "Seeding",
            Kind::Missing => "Files missing",
            Kind::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    /// Unix time.
    pub at: u64,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The oldest entries go first, but "Added" and "Completed" stay.
pub const MAX_EVENTS: usize = 100;

/// What is known about a torrent right now.
pub struct Now {
    pub at: u64,
    pub added_at: u64,
    pub completed_at: Option<u64>,
    /// `None` while the state is only passing through.
    pub state: Option<(Kind, String)>,
}

/// Write down what changed since the last look. True when something did.
pub fn record(log: &mut Vec<Event>, now: Now) -> bool {
    let before = log.len();
    let event = |at, kind| Event {
        at,
        kind,
        note: String::new(),
    };
    if log.is_empty() && now.added_at > 0 {
        log.push(event(now.added_at, Kind::Added));
    }
    if let Some(at) = now.completed_at {
        if !log.iter().any(|e| e.kind == Kind::Completed) {
            log.push(event(at, Kind::Completed));
        }
    }
    if let Some((kind, note)) = now.state {
        let last = log.iter().rev().find(|e| e.kind.is_state()).map(|e| e.kind);
        if last != Some(kind) {
            if last == Some(Kind::Checking) {
                log.push(event(now.at, Kind::Checked));
            }
            if last == Some(Kind::Paused) && !matches!(kind, Kind::Error | Kind::Missing) {
                log.push(event(now.at, Kind::Resumed));
            }
            log.push(Event {
                at: now.at,
                kind,
                note,
            });
        }
    }
    let changed = log.len() != before;
    while log.len() > MAX_EVENTS {
        let kept = |e: &Event| matches!(e.kind, Kind::Added | Kind::Completed);
        let oldest = log.iter().position(|e| !kept(e)).unwrap_or(0);
        log.remove(oldest);
    }
    changed
}
