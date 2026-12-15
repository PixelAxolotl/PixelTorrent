use pixeltorrent::store::{Feed, Settings, Store, StoreError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-store-test-{}-{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn settings_defaults_match_spec() {
    let settings = Settings::default();
    assert_eq!(settings.per_torrent_cap, 50);
    assert_eq!(settings.total_cap, 200);
    assert_eq!(settings.max_active, 5);
    assert_eq!(settings.poll_secs, 300);
}

#[test]
fn old_settings_without_new_fields_still_load() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"x","poll_secs":300}"#,
    )
    .unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.last_used_dir, "");
}

#[test]
fn settings_save_and_load_round_trip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let settings = Settings {
        per_torrent_cap: 10,
        total_cap: 20,
        max_active: 2,
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        poll_secs: 120,
        last_used_dir: String::new(),
        tracker_list_url: pixeltorrent::trackers::DEFAULT_TRACKER_LIST_URL.to_owned(),
        trackers_updated_at: 0,
        down_cap_kbps: 0,
        up_cap_kbps: 0,
        share_ratio: 0.0,
        queue_order: Vec::new(),
    };
    store.save_settings(&settings).unwrap();
    assert_eq!(store.load_settings().unwrap(), settings);
    assert!(PathBuf::from(&settings.save_path).exists());
}

#[test]
fn feeds_add_and_remove_round_trip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let feed = Feed::new("https://example.com/rss", "show");
    assert_eq!(feed.id, Feed::new("https://example.com/rss", "other").id);
    store.add_feed(&feed).unwrap();
    assert_eq!(store.load_feeds().unwrap(), vec![feed.clone()]);
    assert!(store.remove_feed(&feed.id).unwrap());
    assert!(store.load_feeds().unwrap().is_empty());
    assert!(!store.remove_feed(&feed.id).unwrap());
}

#[test]
fn resume_save_load_and_remove_round_trip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_resume("abc123", br#"{"done":false}"#).unwrap();
    assert_eq!(store.load_resume("abc123").unwrap(), br#"{"done":false}"#);
    store.remove_resume("abc123").unwrap();
    assert!(matches!(
        store.load_resume("abc123"),
        Err(StoreError::Io(_))
    ));
}

#[test]
fn resume_rejects_non_hex_infohash() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert!(store.save_resume("../settings", br#"{"v":1}"#).is_err());
    assert!(store.load_resume("../settings").is_err());
    assert!(store.remove_resume("../settings").is_err());
}

#[test]
fn add_feed_rejects_id_collision_with_different_url() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let first = Feed {
        id: "deadbeef".into(),
        url: "https://a.example/rss".into(),
        filter: "x".into(),
        episodes: String::new(),
        must: String::new(),
        must_not: String::new(),
        rule_dir: String::new(),
        last_seen: None,
        seen: Vec::new(),
    };
    let second = Feed {
        id: "deadbeef".into(),
        url: "https://b.example/rss".into(),
        filter: "x".into(),
        episodes: String::new(),
        must: String::new(),
        must_not: String::new(),
        rule_dir: String::new(),
        last_seen: None,
        seen: Vec::new(),
    };
    store.add_feed(&first).unwrap();
    let err = store.add_feed(&second).unwrap_err();
    assert!(matches!(err, StoreError::IdCollision { .. }));
    assert_eq!(store.load_feeds().unwrap(), vec![first]);
}

#[test]
fn corrupt_settings_returns_error_and_keeps_last_good_backup() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let good = Settings::default();
    store.save_settings(&good).unwrap();
    let changed = Settings {
        poll_secs: 120,
        ..Default::default()
    };
    store.save_settings(&changed).unwrap();
    std::fs::write(dir.join("settings.json"), b"{ not json").unwrap();
    let err = store.load_settings().unwrap_err();
    assert!(matches!(err, StoreError::Corrupt { .. }));
    let backup = std::fs::read(dir.join("settings.json.bak")).unwrap();
    assert_eq!(backup, serde_json::to_vec_pretty(&good).unwrap());
}

#[test]
fn corrupt_resume_returns_error_and_keeps_last_good_bak() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_resume("abc123", br#"{"v":1}"#).unwrap();
    store.save_resume("abc123", br#"{"v":2}"#).unwrap();
    std::fs::write(dir.join("resumes").join("abc123.json"), b"{ not json").unwrap();
    let err = store.load_resume("abc123").unwrap_err();
    assert!(matches!(err, StoreError::Corrupt { .. }));
    let backup = std::fs::read(dir.join("resumes").join("abc123.bak")).unwrap();
    assert_eq!(backup, br#"{"v":1}"#);
}

#[test]
fn trackers_save_and_load_round_trip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.load_trackers().unwrap(), None);
    store
        .save_trackers(b"udp://a.example:1337/announce\n")
        .unwrap();
    assert_eq!(
        store.load_trackers().unwrap(),
        Some(b"udp://a.example:1337/announce\n".to_vec())
    );
}

#[test]
fn old_settings_without_tracker_fields_load_with_defaults() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"","poll_secs":300,"last_used_dir":""}"#,
    )
    .unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(
        loaded.tracker_list_url,
        pixeltorrent::trackers::DEFAULT_TRACKER_LIST_URL
    );
    assert_eq!(loaded.trackers_updated_at, 0);
}
