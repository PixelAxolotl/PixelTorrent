//! Download history (PT-06), rule testing (PT-26) and approvals (PT-28).

use pixeltorrent::approvals::{self, Approval, ApprovalState, Approvals};
use pixeltorrent::decision_log::{DecisionLog, LogEntry, MAX_ENTRIES};
use pixeltorrent::rules::{rule_failures, title_matches_rule, DownloadRule};
use pixeltorrent::store::Store;

const TITLE: &str = "[Group] Quiet Harbor - 03 (720p) [HEVC].mkv";

fn entry(at: u64, key: &str, outcome: &str, reason: &str) -> LogEntry {
    LogEntry {
        at,
        feed_id: "f".into(),
        key: key.into(),
        title: key.into(),
        outcome: outcome.into(),
        reason: reason.into(),
        explanation: String::new(),
        source: String::new(),
    }
}

#[test]
fn history_records_each_change_of_answer_once() {
    let mut log = DecisionLog::default();
    assert!(log.record(entry(1, "a", "waiting", "wait-preferred")));
    assert!(log.record(entry(2, "b", "skipped", "duplicate")));
    assert!(!log.record(entry(3, "a", "waiting", "wait-preferred")));
    assert!(log.record(entry(4, "a", "download", "hold-expired")));
    let newest: Vec<u64> = log.newest("", 10).iter().map(|e| e.at).collect();
    assert_eq!(newest, [4, 2, 1]);
    assert_eq!(log.newest("download", 10).len(), 1);
    assert_eq!(log.newest("", 1).len(), 1);
}

#[test]
fn history_filters_group_like_outcomes_and_stays_bounded() {
    let mut log = DecisionLog::default();
    log.record(entry(1, "a", "rule", "rule"));
    log.record(entry(2, "b", "not-followed", "no-rule"));
    assert_eq!(log.newest("download", 10).len(), 1);
    assert_eq!(log.newest("skipped", 10).len(), 1);
    for i in 0..MAX_ENTRIES as u64 + 5 {
        log.record(entry(i, &format!("k{i}"), "skipped", "x"));
    }
    assert_eq!(log.entries.len(), MAX_ENTRIES);
}

fn rule(f: impl FnOnce(&mut DownloadRule)) -> DownloadRule {
    let mut rule = DownloadRule::new("r");
    f(&mut rule);
    rule
}

#[test]
fn rule_test_names_every_failed_condition() {
    let strict = rule(|r| {
        r.show = "Quiet Harbor".into();
        r.resolution = "1080p".into();
        r.group = "Other".into();
        r.must_not = "hevc".into();
    });
    let failed = rule_failures(&strict, TITLE);
    assert_eq!(failed.len(), 3, "{failed:?}");
    assert!(failed[0].contains("720p"), "{failed:?}");
    assert!(failed[1].contains("release group"), "{failed:?}");
    assert!(failed[2].contains("hevc"), "{failed:?}");
    assert!(!title_matches_rule(&strict, TITLE));

    let loose = rule(|r| r.show = "quiet harbor".into());
    assert!(rule_failures(&loose, TITLE).is_empty());
    assert!(!rule_failures(&rule(|_| {}), TITLE).is_empty());
}

fn waiting(key: &str, link: &str) -> Approval {
    Approval {
        feed_id: "f".into(),
        key: key.into(),
        title: format!("Show {key}"),
        link: link.into(),
        rule_name: "r".into(),
        ..Approval::default()
    }
}

#[test]
fn an_answer_is_remembered_for_the_same_release() {
    let mut inbox = Approvals::default();
    assert_eq!(inbox.hold(waiting("a", "magnet:a")), None);
    assert_eq!(
        inbox.hold(waiting("a", "magnet:a")),
        Some(ApprovalState::Pending)
    );
    let id = inbox.pending().next().unwrap().id;
    assert!(inbox.answer(id, false));
    assert!(!inbox.answer(id, true), "already answered");
    // The same link from another feed or under another key.
    assert_eq!(
        inbox.hold(waiting("b", "magnet:a")),
        Some(ApprovalState::Dismissed)
    );
    assert_eq!(inbox.pending().count(), 0);
}

#[test]
fn only_an_enabled_rule_with_the_option_asks() {
    let mut rules = vec![rule(|r| r.show = "Quiet Harbor".into())];
    assert!(approvals::rule_asking(&rules, Some("f"), TITLE).is_none());
    rules[0].require_approval = true;
    assert!(approvals::rule_asking(&rules, Some("f"), TITLE).is_some());
    rules[0].feed_ids = vec!["g".into()];
    assert!(approvals::rule_asking(&rules, Some("f"), TITLE).is_none());
    assert!(approvals::rule_asking(&rules, None, TITLE).is_some());
    rules[0].enabled = false;
    assert!(approvals::rule_asking(&rules, None, TITLE).is_none());
}

#[test]
fn old_rules_do_not_ask() {
    let rule: DownloadRule = serde_json::from_str(r#"{"id":"a","name":"a","show":"x"}"#).unwrap();
    assert!(!rule.require_approval);
}

#[test]
fn answers_are_saved_and_a_dismissal_is_recorded() {
    let dir = std::env::temp_dir().join(format!("pt-inbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir).unwrap();
    let mut inbox = Approvals::default();
    inbox.hold(waiting("a", "magnet:a"));
    inbox.hold(waiting("b", "magnet:b"));
    store.save_approvals(&inbox).unwrap();

    approvals::answer_release(&store, 1, false, 10).unwrap();
    approvals::answer_release(&store, 2, true, 11).unwrap();
    assert!(approvals::answer_release(&store, 2, true, 12).is_err());

    let inbox = store.load_approvals().unwrap();
    assert_eq!(inbox.approved().count(), 1);
    assert_eq!(inbox.pending().count(), 0);
    let log = store.load_decision_log().unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].reason, "dismissed");
    let latest = store.load_decisions().unwrap();
    assert_eq!(latest.get("f", "a").unwrap().outcome, "skipped");
    let _ = std::fs::remove_dir_all(&dir);
}
