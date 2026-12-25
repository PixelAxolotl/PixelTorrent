use pixeltorrent::decisions::{explain_reason, DecisionRecord, Decisions};
use pixeltorrent::following::{self, Picks};
use pixeltorrent::series::{EpisodeState, Series};
use pixeltorrent::store::Store;
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.test/rss";

fn record(feed: &str, key: &str, title: &str, explanation: &str) -> DecisionRecord {
    DecisionRecord {
        feed_id: feed.to_owned(),
        key: key.to_owned(),
        title: title.to_owned(),
        outcome: "skipped".to_owned(),
        action: "ignore".to_owned(),
        reason: "duplicate".to_owned(),
        explanation: explanation.to_owned(),
        series_id: Some("quiet-harbor".to_owned()),
        series_title: Some("Quiet Harbor".to_owned()),
        rule_name: None,
        winner_title: Some("Winner S01E01 1080p".to_owned()),
        decided_at: 42,
    }
}

#[test]
fn latest_decision_replaces_the_previous_one_for_that_item() {
    let mut log = Decisions::default();
    log.put(record("feed-a", "k1", "Show S01E01", "first"));
    log.put(record("feed-a", "k2", "Show S01E02", "other item"));
    log.put(record("feed-b", "k1", "Show S01E01", "other feed"));
    assert_eq!(log.items.len(), 3);

    log.put(record("feed-a", "k1", "Show S01E01", "second"));
    assert_eq!(log.items.len(), 3, "one record per feed item, no history");
    let got = log.get("feed-a", "k1").unwrap();
    assert_eq!(got.explanation, "second");
    assert_eq!(got.winner_title.as_deref(), Some("Winner S01E01 1080p"));
    assert_eq!(log.get("feed-b", "k1").unwrap().explanation, "other feed");

    // Persists across a store round-trip.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-decisions-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    store.save_decisions(&log).unwrap();
    let loaded = store.load_decisions().unwrap();
    assert_eq!(loaded.get("feed-a", "k1").unwrap().explanation, "second");
    assert_eq!(loaded.items.len(), 3);
}

#[test]
fn every_reason_code_has_a_plain_explanation() {
    let reasons = [
        "new-episode",
        "partial-batch",
        "season-pack",
        "better-release",
        "replace-hold",
        "hold-expired",
        "wait-preferred",
        "wait-expired",
        "duplicate",
        "covered-by-pack",
        "season-covered",
        "already-upgraded",
        "video-codec-mismatch",
        "audio-codec-mismatch",
        "audio-channels-mismatch",
        "source-mismatch",
        "version-mismatch",
        "below-min-quality",
        "above-max-resolution",
        "required-group-mismatch",
        "avoided-group",
        "batch-skipped",
        "single-skipped",
        "outside-follow-start",
        "no-episode",
        "title-mismatch",
        "torrent-fetch-failed",
        "rule",
        "rule-cooldown",
        "not-followed",
        "no-rule",
    ];
    for reason in reasons {
        let text = explain_reason(reason, "Item", None, Some("Show"));
        assert!(!text.is_empty(), "{reason}");
        assert!(!text.contains("Skipped: Skipped"), "{reason}: {text}");
        assert_ne!(
            text,
            format!("Skipped: {reason}."),
            "unmapped reason {reason}"
        );
    }
    assert!(explain_reason("wait-expired", "x", None, Some("Show")).contains("wait window"));
    assert!(explain_reason("new-episode", "x", None, Some("Show")).contains("Show"));
    assert!(explain_reason("wait-preferred", "x", None, Some("Show")).starts_with("Waiting"));
    assert!(explain_reason("rule", "x", None, None).contains("rule"));
    assert!(explain_reason("duplicate", "mine", Some("other"), None).contains("other"));
    assert!(explain_reason("duplicate", "same", Some("same"), None).contains("already have"));
    // Unknown codes still produce something readable.
    assert!(explain_reason("something-new", "x", None, None).contains("something-new"));
}

#[test]
fn item_status_uses_the_stored_decision_explanation() {
    let mut series = Series::new("quiet-harbor", "Quiet Harbor");
    series.exact = true;
    series.feed_urls = vec![URL.to_owned()];
    series.episodes.insert(
        "S01E01".to_owned(),
        EpisodeState {
            job_id: "job1".to_owned(),
            title: "Winner S01E01 1080p".to_owned(),
            link: "magnet:?old".to_owned(),
            quality_rank: 9,
            resolution: "1080p".to_owned(),
            added_at: 1,
            ..Default::default()
        },
    );
    let series_list = vec![series];
    let title = "Quiet Harbor S01E01 720p";
    let picked = following::item_status_with_record(
        &series_list,
        URL,
        &Picks::new(),
        title,
        None,
        500,
        None,
    );
    assert!(picked.followed);
    assert!(!picked.will_download);
    assert!(picked.text.contains("You follow Quiet Harbor"));
    assert!(picked.text.contains("another release won"));
    assert!(picked.text.contains("Winner S01E01 1080p"));

    let stored = record("feed-a", "k1", title, "Skipped: saved reason from poll.");
    let with_record = following::item_status_with_record(
        &series_list,
        URL,
        &Picks::new(),
        title,
        None,
        500,
        Some(&stored),
    );
    assert_eq!(with_record.text, "Skipped: saved reason from poll.");
    assert_eq!(with_record.series_id.as_deref(), Some("quiet-harbor"));

    // A record from another title, or without a series, does not override.
    let other = record("feed-a", "k2", "Different Title", "wrong");
    let fallback = following::item_status_with_record(
        &series_list,
        URL,
        &Picks::new(),
        title,
        None,
        500,
        Some(&other),
    );
    assert_eq!(fallback.text, picked.text);
    let mut no_series = record("feed-a", "k1", title, "wrong");
    no_series.series_id = None;
    let fallback = following::item_status_with_record(
        &series_list,
        URL,
        &Picks::new(),
        title,
        None,
        500,
        Some(&no_series),
    );
    assert_eq!(fallback.text, picked.text);

    // Followed item that will download keeps the download wording even when a
    // skipped record for the same title exists.
    let fresh = "Quiet Harbor S01E02 1080p";
    let stale = record("feed-a", "k3", fresh, "old skipped text");
    let downloading = following::item_status_with_record(
        &series_list,
        URL,
        &Picks::new(),
        fresh,
        None,
        500,
        Some(&stale),
    );
    assert!(downloading.will_download);
    assert!(downloading.text.contains("Will download automatically"));
}
