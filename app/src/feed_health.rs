//! How the refreshes of each feed went, for the Feed health view. A refresh
//! that found nothing new is a success; only a failed one is a problem.

use serde::{Deserialize, Serialize};

const DAY: u64 = 86_400;
/// Days without a new release after which a working feed counts as inactive.
const INACTIVE_DAYS: u64 = 30;
/// Failures kept per feed.
const KEPT_FAILURES: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedHealth {
    /// Unix time of the last successful refresh; 0 = none yet.
    pub ok_at: u64,
    /// Releases the last successful refresh had for the first time.
    pub new_count: usize,
    /// When a refresh last had a new release, or the first one with none.
    pub new_at: u64,
    /// Failed refreshes since the last successful one.
    pub failed_in_a_row: u32,
    /// The latest failures, newest first.
    pub failures: Vec<Failure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub at: u64,
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    NotChecked,
    Working,
    /// Failed refreshes in a row.
    Failing(u32),
    /// Works, but had nothing new for this many days.
    Inactive(u64),
}

impl FeedHealth {
    pub fn refreshed(&mut self, now: u64, new_count: usize) {
        if new_count > 0 || self.new_at == 0 {
            self.new_at = now;
        }
        self.ok_at = now;
        self.new_count = new_count;
        self.failed_in_a_row = 0;
    }

    pub fn failed(&mut self, now: u64, url: &str, error: &str) {
        self.failed_in_a_row += 1;
        let error = without_address(error, url).to_owned();
        self.failures.insert(0, Failure { at: now, error });
        self.failures.truncate(KEPT_FAILURES);
    }

    pub fn state(&self, now: u64) -> State {
        let idle_days = now.saturating_sub(self.new_at) / DAY;
        if self.failed_in_a_row > 0 {
            State::Failing(self.failed_in_a_row)
        } else if self.ok_at == 0 {
            State::NotChecked
        } else if idle_days >= INACTIVE_DAYS {
            State::Inactive(idle_days)
        } else {
            State::Working
        }
    }
}

/// The message up to the feed's address, which may hold a private token.
fn without_address<'a>(error: &'a str, url: &str) -> &'a str {
    let end = [" for url (", url]
        .iter()
        .filter(|part| !part.is_empty())
        .filter_map(|part| error.find(part))
        .min()
        .unwrap_or(error.len());
    let kept = error[..end].trim_end();
    kept.strip_suffix(" for").unwrap_or(kept)
}

/// "5 min ago", for a time in the past.
pub fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    let (count, unit) = match secs {
        0..60 => return "just now".to_owned(),
        60..3600 => (secs / 60, "min"),
        3600..DAY => (secs / 3600, "h"),
        _ => (secs / DAY, if secs < 2 * DAY { "day" } else { "days" }),
    };
    format!("{count} {unit} ago")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_rounded_down_to_one_unit() {
        let texts =
            [0, 59, 60, 3599, 7200, DAY, 3 * DAY].map(|secs| ago(10 * DAY, 10 * DAY - secs));
        assert_eq!(
            texts,
            [
                "just now",
                "just now",
                "1 min ago",
                "59 min ago",
                "2 h ago",
                "1 day ago",
                "3 days ago"
            ]
        );
    }
}
