use pixeltorrent::commands::{self, RuleInput};
use pixeltorrent::rules::{self, DownloadRule};
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-rule-editor-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn empty_rule_is_rejected_and_inert() {
    let dir = fresh_dir("empty");
    let store = Store::open(&dir).unwrap();
    let input = RuleInput {
        name: "blank".to_owned(),
        enabled: true,
        ..Default::default()
    };
    let err = commands::add_rule(&store, &input).unwrap_err();
    assert_eq!(err.code, "bad_rule");
    assert!(err.message.contains("filter"));
    assert!(store.load_rules().unwrap().is_empty());
    let empty = DownloadRule::new("blank");
    assert!(!empty.applies_to("feed-1"));
    assert!(rules::matching_rule_due(&[empty], "feed-1", "Anything", 100).is_none());
}

#[test]
fn feed_scope_validation_and_canonicalization() {
    let all = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
    let err = commands::rule_feed_scope(&all, &[]).unwrap_err();
    assert_eq!(err.code, "bad_rule");
    assert!(
        commands::rule_feed_scope(&all, &["a".to_owned(), "c".to_owned()]).unwrap()
            == vec!["a".to_owned(), "c".to_owned()]
    );
    assert!(
        commands::rule_feed_scope(&all, &["c".to_owned(), "a".to_owned(), "b".to_owned()])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn facet_ticks_seed_from_rule_fields() {
    let mut rule = DownloadRule::new("show");
    rule.resolution = "1080p, 720p".to_owned();
    rule.video_codec = "HEVC".to_owned();
    rule.audio_codec = "AAC".to_owned();
    rule.source = "WEBRip".to_owned();
    rule.group = "SubsPlease".to_owned();
    let ticks = commands::rule_facet_ticks(&rule);
    assert_eq!(
        ticks,
        vec![
            ("Resolution".to_owned(), "1080p".to_owned()),
            ("Resolution".to_owned(), "720p".to_owned()),
            ("Video".to_owned(), "HEVC".to_owned()),
            ("Audio".to_owned(), "AAC".to_owned()),
            ("Source".to_owned(), "WEBRip".to_owned()),
            ("Group".to_owned(), "SubsPlease".to_owned()),
        ]
    );
}

#[test]
fn cooldown_fires_once_per_poll_and_skips_rule_for_rest_of_tick() {
    let mut first = DownloadRule::new("first");
    first.show = "Show".to_owned();
    first.ignore_days = 7;
    let mut second = DownloadRule::new("second");
    second.show = "Show".to_owned();
    let mut list = vec![first, second];
    let first_id = list[0].id.clone();
    let second_id = list[1].id.clone();
    let now = 1_800_000_000;
    let mut fired = HashSet::new();
    assert_eq!(
        rules::matching_rule_available(&list, "f", "Show S01E01", now, &fired)
            .map(|r| r.id.clone()),
        Some(first_id.clone())
    );
    assert!(rules::mark_rule_fired(
        &mut list, &mut fired, &first_id, now
    ));
    assert_eq!(list[0].last_matched_at, Some(now));
    assert_eq!(
        rules::matching_rule_available(&list, "f", "Show S01E01", now, &fired)
            .map(|r| r.id.clone()),
        Some(second_id.clone())
    );
    assert!(!rules::mark_rule_fired(
        &mut list, &mut fired, &second_id, now
    ));
    assert!(fired.contains(&first_id) && !fired.contains(&second_id));

    // After every eligible rule cooled, an item that matched at fetch time
    // must be gated out instead of falling back to default downloads.
    let mut one = DownloadRule::new("only");
    one.show = "Show".to_owned();
    one.ignore_days = 7;
    let one_id = one.id.clone();
    let mut rules = vec![one];
    let mut fired = HashSet::new();
    assert!(rules::has_applicable_rule(&rules, "f"));
    assert!(rules::matching_rule_available(&rules, "f", "Show S01E02", now, &fired).is_some());
    assert!(rules::mark_rule_fired(&mut rules, &mut fired, &one_id, now));
    assert!(rules::matching_rule_available(&rules, "f", "Show S01E03", now, &fired).is_none());
    assert!(rules::has_applicable_rule(&rules, "f"));
}
