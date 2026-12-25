//! Automatic tagging rules (PT-27).
use pixeltorrent::tags::{TagError, TagRule, Tags};

const GB: u64 = 1024 * 1024 * 1024;
const NAME: &str = "[Sub] Quiet Harbor - 01 [1080p][HEVC].mkv";

fn rule(tag: &str) -> TagRule {
    TagRule {
        tag: tag.to_owned(),
        ..Default::default()
    }
}

#[test]
fn every_condition_must_match() {
    let mut tags = Tags::default();
    tags.add_rule(TagRule {
        resolution: "1080p".into(),
        codec: "HEVC".into(),
        group: "sub".into(),
        max_mb: 2048,
        ..rule("Small HD")
    })
    .unwrap();
    // Too big, and size not known yet.
    assert!(!tags.apply_rules([("a", NAME, 3 * GB)]));
    assert!(!tags.apply_rules([("a", NAME, 0)]));
    assert!(tags.apply_rules([("a", NAME, GB)]));
    assert_eq!(tags.tags_for("a"), ["Small HD"]);
    assert!(!tags.apply_rules([("b", "[Other] Show - 01 [720p]", GB)]));
}

#[test]
fn manual_tags_are_kept_not_doubled_and_a_removed_tag_stays_off() {
    let mut tags = Tags::default();
    tags.assign("a", "Keep").unwrap();
    tags.assign("a", "hd").unwrap();
    tags.add_rule(TagRule {
        resolution: "1080p".into(),
        ..rule("HD")
    })
    .unwrap();
    assert!(tags.apply_rules([("a", NAME, GB)]));
    assert_eq!(tags.tags_for("a"), ["hd", "Keep"]);
    assert!(tags.unassign("a", "hd"));
    assert!(!tags.apply_rules([("a", NAME, GB)]));
    assert_eq!(tags.tags_for("a"), ["Keep"]);
    // A job removed and added again is new.
    assert!(tags.remove_job("a"));
    assert!(tags.apply_rules([("a", NAME, GB)]));
}

#[test]
fn feed_rules_use_where_the_download_came_from() {
    let mut tags = Tags::default();
    let id = tags
        .add_rule(TagRule {
            feed_id: "nyaa".into(),
            resolution: "720p".into(),
            ..rule("From Nyaa")
        })
        .unwrap();
    assert!(!tags.apply_rules([("a", "download", 0)]));
    tags.record_source("a", "nyaa", "Harbor - 01 [720p]");
    assert!(tags.apply_rules([("a", "download", 0)]));
    assert!(tags.remove_rule(id));
    assert_eq!(tags.tags_for("a"), ["From Nyaa"]);
    assert!(tags.applied.is_empty());
}

#[test]
fn a_rule_needs_a_tag_a_condition_and_a_sane_size() {
    let mut tags = Tags::default();
    assert_eq!(tags.add_rule(rule("x")), Err(TagError::NoCondition));
    let sized = TagRule {
        min_mb: 5,
        max_mb: 4,
        ..rule("x")
    };
    assert_eq!(tags.add_rule(sized), Err(TagError::SizeRange));
    let unnamed = TagRule {
        min_mb: 5,
        ..rule(" ")
    };
    assert_eq!(tags.add_rule(unnamed), Err(TagError::Empty));
    assert!(tags.rules.is_empty() && tags.names.is_empty());
    let old: Tags = serde_json::from_str(r#"{"names":["a"]}"#).unwrap();
    assert!(old.rules.is_empty());
}
