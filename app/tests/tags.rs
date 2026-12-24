#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands;
use pixeltorrent::store::Store;
use pixeltorrent::tags::Tags;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-tags-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[test]
fn tags_roundtrip_through_store() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.load_tags().unwrap(), Tags::default());

    let mut tags = store.load_tags().unwrap();
    assert_eq!(
        tags.toggle("hash1", "Anime").unwrap(),
        ("Anime".into(), true)
    );
    tags.assign("hash1", "Keep").unwrap();
    tags.assign("hash2", "anime").unwrap();
    store.save_tags(&tags).unwrap();

    let loaded = store.load_tags().unwrap();
    assert_eq!(loaded.tags_for("hash1"), vec!["Anime", "Keep"]);
    assert_eq!(loaded.tags_for("hash2"), vec!["Anime"]);
    assert_eq!(loaded.names, vec!["Anime", "Keep"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn job_tag_commands_persist_toggles_and_reject_bad_names() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert!(commands::toggle_job_tag(&store, "hash1", "Anime").unwrap());
    assert!(!commands::toggle_job_tag(&store, "hash1", "anime").unwrap());
    assert_eq!(
        commands::create_job_tag(&store, "hash2", " Keep ").unwrap(),
        "Keep"
    );
    let loaded = store.load_tags().unwrap();
    assert_eq!(loaded.tags_for("hash1"), Vec::<String>::new());
    assert_eq!(loaded.tags_for("hash2"), vec!["Keep"]);
    assert_eq!(loaded.names, vec!["Anime", "Keep"]);
    let err = commands::create_job_tag(&store, "hash2", "bad\ntag").unwrap_err();
    assert_eq!(err.code, "bad_tag");
    assert_eq!(store.load_tags().unwrap(), loaded);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_tags_falls_back_to_backup() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut tags = Tags::default();
    tags.assign("hash1", "Keep").unwrap();
    store.save_tags(&tags).unwrap();
    // Second save creates tags.json.bak with the first good copy.
    tags.assign("hash1", "Anime").unwrap();
    store.save_tags(&tags).unwrap();
    std::fs::write(dir.join("tags.json"), b"{not json").unwrap();

    let loaded = store.load_tags().unwrap();
    assert_eq!(loaded.tags_for("hash1"), vec!["Keep"]);
    let _ = std::fs::remove_dir_all(&dir);
}
