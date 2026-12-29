#[path = "common/temp.rs"]
mod temp;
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
    temp::prepare(&dir);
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
        ui: Default::default(),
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
        trackers_failures: 0,
        trackers_retry_at: 0,
        ..Default::default()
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
        name: String::new(),
        filter: "x".into(),
        episodes: String::new(),
        must: String::new(),
        must_not: String::new(),
        rule_dir: String::new(),
        min_quality: String::new(),
        source: String::new(),
        video_codec: String::new(),
        audio_codec: String::new(),
        version: String::new(),
        group: String::new(),
        follow_quality: String::new(),
        show_folders: true,
        last_seen: None,
        seen: Vec::new(),
    };
    let second = Feed {
        id: "deadbeef".into(),
        url: "https://b.example/rss".into(),
        name: String::new(),
        filter: "x".into(),
        episodes: String::new(),
        must: String::new(),
        must_not: String::new(),
        rule_dir: String::new(),
        min_quality: String::new(),
        source: String::new(),
        video_codec: String::new(),
        audio_codec: String::new(),
        version: String::new(),
        group: String::new(),
        follow_quality: String::new(),
        show_folders: true,
        last_seen: None,
        seen: Vec::new(),
    };
    store.add_feed(&first).unwrap();
    let err = store.add_feed(&second).unwrap_err();
    assert!(matches!(err, StoreError::IdCollision { .. }));
    assert_eq!(store.load_feeds().unwrap(), vec![first]);
}

#[test]
fn corrupt_settings_falls_back_to_last_good_backup_and_heals() {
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
    let (loaded, notice) = store.load_settings_recover().unwrap();
    assert!(notice.is_some(), "user must be told the backup was used");
    assert_eq!(loaded, good);
    let backup = std::fs::read(dir.join("settings.json.bak")).unwrap();
    assert_eq!(backup, serde_json::to_vec_pretty(&good).unwrap());
    // Main file is healed so a later save starts from good settings.
    assert_eq!(store.load_settings().unwrap(), good);
}

#[test]
fn corrupt_settings_without_backup_is_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(dir.join("settings.json"), b"{ not json").unwrap();
    assert!(matches!(
        store.load_settings_recover(),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn corrupt_resume_falls_back_to_last_good_bak_and_heals() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_resume("abc123", br#"{"v":1}"#).unwrap();
    store.save_resume("abc123", br#"{"v":2}"#).unwrap();
    let main = dir.join("resumes").join("abc123.json");
    let bak = dir.join("resumes").join("abc123.bak");
    std::fs::write(&main, b"{ not json").unwrap();
    assert_eq!(store.load_resume("abc123").unwrap(), br#"{"v":1}"#);
    // Backup untouched, main healed.
    assert_eq!(std::fs::read(&bak).unwrap(), br#"{"v":1}"#);
    assert_eq!(std::fs::read(&main).unwrap(), br#"{"v":1}"#);
    // Both copies bad → Corrupt.
    std::fs::write(&main, b"{ not json").unwrap();
    std::fs::write(&bak, b"{ also not json").unwrap();
    assert!(matches!(
        store.load_resume("abc123"),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn queue_is_saved_outside_settings_json() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let settings = Settings {
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        ..Default::default()
    };
    store.save_settings(&settings).unwrap();
    let before = std::fs::read(dir.join("settings.json")).unwrap();
    let order = vec!["bbb".to_owned(), "aaa".to_owned()];
    store.save_queue(&order).unwrap();
    assert_eq!(store.load_queue().unwrap(), order);
    let after = std::fs::read(dir.join("settings.json")).unwrap();
    assert_eq!(before, after, "save_queue must not rewrite settings.json");
    let settings_text = String::from_utf8(after).unwrap();
    assert!(!settings_text.contains("queue_order"));
    // Even a corrupt settings.json does not lose the queue.
    std::fs::write(dir.join("settings.json"), b"{ not json").unwrap();
    assert_eq!(store.load_queue().unwrap(), order);
}

#[test]
fn legacy_queue_order_in_settings_json_is_migrated_on_read() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert!(!dir.join("queue.json").exists());
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"x","poll_secs":300,"queue_order":["id1","id2"]}"#,
    )
    .unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.poll_secs, 300);
    assert_eq!(store.load_queue().unwrap(), vec!["id1", "id2"]);
    // Saving the queue writes queue.json; the legacy copy is ignored after.
    store.save_queue(&["id2".to_owned()]).unwrap();
    assert!(dir.join("queue.json").exists());
    assert_eq!(store.load_queue().unwrap(), vec!["id2"]);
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

#[test]
fn settings_changed_on_disk_are_read_again() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut settings = Settings {
        poll_secs: 111,
        ..Settings::default()
    };
    store.save_settings(&settings).unwrap();
    assert_eq!(store.load_settings().unwrap().poll_secs, 111);
    settings.poll_secs = 222;
    let raw = serde_json::to_vec_pretty(&settings).unwrap();
    std::fs::write(dir.join("settings.json"), raw).unwrap();
    assert_eq!(store.load_settings().unwrap().poll_secs, 222);
}
