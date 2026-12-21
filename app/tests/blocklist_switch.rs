use pixeltorrent::commands::save_settings;
use pixeltorrent::peersession::{session_options_from, SessionConfig};
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-blocklist-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn disabled_blocklist_is_inert_even_with_stored_fields() {
    let (path, file_url) = if cfg!(windows) {
        ("C:/somewhere/list.txt", "file:///C:/somewhere/list.txt")
    } else {
        ("/somewhere/list.txt", "file:///somewhere/list.txt")
    };
    let mut s = Settings {
        save_path: fresh_dir("cfg").to_string_lossy().into_owned(),
        blocklist_url: "https://example.com/list.txt".to_owned(),
        blocklist_path: path.to_owned(),
        blocklist_enabled: false,
        ..Default::default()
    };
    let cfg = SessionConfig::from_settings(&s);
    assert!(cfg.blocklist_path.is_none());
    assert!(session_options_from(&s).blocklist_url.is_none());

    s.blocklist_enabled = true;
    let cfg = SessionConfig::from_settings(&s);
    assert!(cfg.blocklist_path.is_none());
    assert_eq!(
        session_options_from(&s).blocklist_url.as_deref(),
        Some("https://example.com/list.txt")
    );
    s.blocklist_url.clear();
    let cfg = SessionConfig::from_settings(&s);
    assert_eq!(
        cfg.blocklist_path.as_deref(),
        Some(std::path::Path::new(path))
    );
    assert_eq!(
        session_options_from(&s).blocklist_url.as_deref(),
        Some(file_url)
    );
}

#[test]
fn saved_blocklist_validates_only_when_enabled() {
    let dir = fresh_dir("save");
    let store = Store::open(&dir).unwrap();
    let mut s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        blocklist_enabled: false,
        blocklist_url: "https://example.com/list.txt".to_owned(),
        blocklist_path: "Z:/missing/list.txt".to_owned(),
        ..Default::default()
    };
    save_settings(&store, &s).unwrap();

    s.blocklist_enabled = true;
    s.blocklist_path.clear();
    s.blocklist_url.clear();
    let err = save_settings(&store, &s).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.to_lowercase().starts_with("blocklist"));

    s.blocklist_path = "Z:/missing/list.txt".to_owned();
    let err = save_settings(&store, &s).unwrap_err();
    assert!(err.message.starts_with("Blocklist file or URL"));

    s.blocklist_url = "https://example.com/list.txt".to_owned();
    save_settings(&store, &s).unwrap();

    s.blocklist_url = "not a url".to_owned();
    let err = save_settings(&store, &s).unwrap_err();
    assert!(err.message.starts_with("Blocklist URL"));

    s.blocklist_url = "https://:443".to_owned();
    let err = save_settings(&store, &s).unwrap_err();
    assert!(err.message.starts_with("Blocklist URL"), "{}", err.message);
}

#[test]
fn disabled_malformed_blocklist_url_does_not_block_saving() {
    let dir = fresh_dir("disabled-bad-url");
    let store = Store::open(&dir).unwrap();
    let s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        blocklist_enabled: false,
        blocklist_url: "https://:443".to_owned(),
        ..Default::default()
    };
    save_settings(&store, &s).unwrap();
}

#[test]
fn tracker_url_rejects_missing_host() {
    let dir = fresh_dir("tracker-host");
    let store = Store::open(&dir).unwrap();
    let mut s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    s.tracker_list_url = "https://:443".to_owned();
    let err = save_settings(&store, &s).unwrap_err();
    assert!(
        err.message.starts_with("Tracker list URL"),
        "{}",
        err.message
    );
}

#[test]
fn tracker_list_url_validation_error_names_field() {
    let dir = fresh_dir("trackers");
    let store = Store::open(&dir).unwrap();
    let mut s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    s.tracker_list_url = "not a url".to_owned();
    let err = save_settings(&store, &s).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.starts_with("Tracker list URL"));
    let mut s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    s.tracker_list_url = "https://example.com/trackers.txt".to_owned();
    s.trackers_updated_at = 12_345;
    save_settings(&store, &s).unwrap();
    // Changed URL drops the cached fetch time so the next poll refetches.
    let old = store.load_settings().unwrap();
    assert_eq!(old.trackers_updated_at, 12_345);
    assert_eq!(old.tracker_list_url, "https://example.com/trackers.txt");
}
