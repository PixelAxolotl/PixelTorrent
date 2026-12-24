#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::store::Store;
use pixeltorrent::trackers::{
    needs_update, parse_tracker_list, refresh_if_needed, DEFAULT_TRACKER_LIST_URL,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(200);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-trackers-test-{}-{n}",
        std::process::id()
    ));
    temp::prepare(&dir);
    dir
}

#[test]
fn default_url_points_at_ngosang_best_list() {
    assert!(DEFAULT_TRACKER_LIST_URL.contains("ngosang/trackerslist"));
    assert!(DEFAULT_TRACKER_LIST_URL.contains("trackers_best.txt"));
}

#[test]
fn parse_keeps_valid_trims_skips_comments_and_blanks() {
    let input = b"\n# a comment\n  udp://tracker.opentrackr.org:1337/announce  \n\nhttp://example.com/announce\nnot a url\n";
    let out = parse_tracker_list(input);
    assert_eq!(
        out,
        vec![
            "udp://tracker.opentrackr.org:1337/announce",
            "http://example.com/announce",
        ]
    );
}

#[test]
fn parse_dedupes_repeat_lines() {
    let input = b"udp://a.example:1337/announce\nudp://a.example:1337/announce\n";
    assert_eq!(
        parse_tracker_list(input),
        vec!["udp://a.example:1337/announce"]
    );
}

#[test]
fn parse_empty_input_gives_empty_list() {
    assert!(parse_tracker_list(b"# only a comment\n\n").is_empty());
}

#[test]
fn needs_update_after_24h() {
    assert!(needs_update(0, 86_401));
    assert!(needs_update(1000, 1000 + 86_400));
    assert!(!needs_update(1000, 1000 + 86_399));
}

const TWO_TRACKERS: &[u8] = b"udp://a.example:1337/announce\nhttp://b.example/announce\n";

fn stale_store(dir: &PathBuf, raw: &[u8], updated_at: u64) -> Store {
    let store = Store::open(dir).unwrap();
    store.save_trackers(raw).unwrap();
    let mut settings = store.load_settings().unwrap();
    settings.trackers_updated_at = updated_at;
    store.save_settings(&settings).unwrap();
    store
}

#[test]
fn refresh_skips_fetch_when_fresh() {
    let dir = fresh_dir();
    let settings_holder = Store::open(&dir).unwrap();
    let mut settings = settings_holder.load_settings().unwrap();
    settings.trackers_updated_at = 10_000;
    settings_holder.save_settings(&settings).unwrap();
    let out = refresh_if_needed(
        &settings_holder,
        &|_| -> Result<Vec<u8>, String> { panic!("must not fetch when fresh") },
        10_000 + 1_000,
    );
    assert_eq!(out, Ok(None));
}

#[test]
fn refresh_fetches_saves_and_stamps_when_stale() {
    let dir = fresh_dir();
    let store = stale_store(&dir, b"udp://old.example/announce\n", 0);
    let out = refresh_if_needed(
        &store,
        &|_| -> Result<Vec<u8>, String> { Ok(TWO_TRACKERS.to_vec()) },
        90_000,
    );
    assert_eq!(out, Ok(Some(2)));
    assert_eq!(store.load_trackers().unwrap(), Some(TWO_TRACKERS.to_vec()));
    assert_eq!(store.load_settings().unwrap().trackers_updated_at, 90_000);
}

#[test]
fn refresh_keeps_old_list_on_fetch_error() {
    let dir = fresh_dir();
    let old = b"udp://old.example/announce\n";
    let store = stale_store(&dir, old, 0);
    let out = refresh_if_needed(
        &store,
        &|_| -> Result<Vec<u8>, String> { Err("net down".to_owned()) },
        90_000,
    );
    assert!(out.is_err());
    assert_eq!(store.load_trackers().unwrap(), Some(old.to_vec()));
    assert_eq!(store.load_settings().unwrap().trackers_updated_at, 0);
}

#[test]
fn refresh_rejects_empty_parse() {
    let dir = fresh_dir();
    let old = b"udp://old.example/announce\n";
    let store = stale_store(&dir, old, 0);
    let out = refresh_if_needed(
        &store,
        &|_| -> Result<Vec<u8>, String> { Ok(b"# nothing usable\n\n".to_vec()) },
        90_000,
    );
    assert!(out.is_err());
    assert_eq!(store.load_trackers().unwrap(), Some(old.to_vec()));
    assert_eq!(store.load_settings().unwrap().trackers_updated_at, 0);
}
