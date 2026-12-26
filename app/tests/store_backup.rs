#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::store::{CachedEntry, Store, StoreError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-store-backup-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

fn entry(key: &str) -> CachedEntry {
    CachedEntry {
        title: key.to_owned(),
        link: format!("https://example.com/{key}"),
        time: 1,
        key: key.to_owned(),
    }
}

#[test]
fn queue_recovers_from_backup_and_heals_main() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_queue(&["a".into(), "b".into()]).unwrap();
    store.save_queue(&["c".into(), "d".into()]).unwrap();
    std::fs::write(dir.join("queue.json"), b"{broken").unwrap();

    assert_eq!(store.load_queue().unwrap(), vec!["a", "b"]);
    let healed: Vec<String> =
        serde_json::from_slice(&std::fs::read(dir.join("queue.json")).unwrap()).unwrap();
    assert_eq!(healed, vec!["a", "b"]);
}

#[test]
fn queue_corrupt_main_and_backup_is_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_queue(&["a".into()]).unwrap();
    store.save_queue(&["b".into()]).unwrap();
    std::fs::write(dir.join("queue.json"), b"{broken").unwrap();
    std::fs::write(dir.join("queue.json.bak"), b"{broken").unwrap();

    assert!(matches!(
        store.load_queue(),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn search_cache_recovers_from_backup_and_heals_main() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_entry_cache("feed", &[entry("old")]).unwrap();
    store.save_entry_cache("feed", &[entry("new")]).unwrap();
    std::fs::write(dir.join("search_cache.json"), b"{broken").unwrap();

    assert_eq!(store.load_entry_cache("feed").unwrap(), vec![entry("old")]);
    let healed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("search_cache.json")).unwrap()).unwrap();
    assert!(healed.is_object());
}

#[test]
fn search_cache_corrupt_main_and_backup_is_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_entry_cache("feed", &[entry("old")]).unwrap();
    store.save_entry_cache("feed", &[entry("new")]).unwrap();
    std::fs::write(dir.join("search_cache.json"), b"{broken").unwrap();
    std::fs::write(dir.join("search_cache.json.bak"), b"{broken").unwrap();

    assert!(matches!(
        store.load_entry_cache("feed"),
        Err(StoreError::Corrupt { .. })
    ));
}

#[test]
fn picks_recover_from_backup_and_heal_main() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let first = [("x".to_owned(), "Show A".to_owned())]
        .into_iter()
        .collect();
    let second = [("y".to_owned(), "Show B".to_owned())]
        .into_iter()
        .collect();
    store.save_picks(&first).unwrap();
    store.save_picks(&second).unwrap();
    std::fs::write(dir.join("picks.json"), b"{broken").unwrap();

    assert_eq!(store.load_picks().unwrap(), first);
    let healed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("picks.json")).unwrap()).unwrap();
    assert!(healed.is_object());
}

#[test]
fn picks_corrupt_main_and_backup_is_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let picks = [("x".to_owned(), "Show A".to_owned())]
        .into_iter()
        .collect();
    store.save_picks(&picks).unwrap();
    store.save_picks(&picks).unwrap();
    std::fs::write(dir.join("picks.json"), b"{broken").unwrap();
    std::fs::write(dir.join("picks.json.bak"), b"{broken").unwrap();

    assert!(matches!(
        store.load_picks(),
        Err(StoreError::Corrupt { .. })
    ));
}

/// The queue order is saved every minute and the feeds on every poll, mostly
/// without a change.
#[test]
fn saving_the_same_again_leaves_the_file_alone() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let (file, backup) = (dir.join("queue.json"), dir.join("queue.json.bak"));
    store.save_queue(&["a".into()]).unwrap();
    store.save_queue(&["b".into()]).unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let opened = std::fs::File::options().write(true).open(&file).unwrap();
    opened.set_modified(old).unwrap();
    drop(opened);

    store.save_queue(&["b".into()]).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), old);
    assert!(std::fs::read_to_string(&backup).unwrap().contains('a'));

    store.save_queue(&["c".into()]).unwrap();
    assert_eq!(store.load_queue().unwrap(), ["c"]);
    // A file without a backup gets one, changed or not.
    std::fs::remove_file(&backup).unwrap();
    store.save_queue(&["c".into()]).unwrap();
    assert!(backup.exists());
}
