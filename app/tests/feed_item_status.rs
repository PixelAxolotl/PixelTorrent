use pixeltorrent::commands;
use pixeltorrent::following::{self, Picks};
use pixeltorrent::rules::{self, DownloadRule};
use pixeltorrent::store::{Feed, Store};
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.test/rss";
const EP1: &str = "[Sub] Quiet Harbor - 01 [1080p]";
const EP2: &str = "[Sub] Quiet Harbor - 02 [1080p]";

fn store() -> (Store, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-item-status-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed_subscription(&store, URL, "").unwrap();
    (store, id)
}

#[test]
fn unfollowed_item_says_follow_the_show() {
    let status = following::item_status(&[], URL, &Picks::new(), EP2, None, 10);
    assert!(!status.followed && !status.will_download);
    assert_eq!(status.show.as_deref(), Some("Quiet Harbor"));
    assert!(status.text.contains("Follow Quiet Harbor"), "{}", status.text);
}

#[test]
fn rule_match_names_the_rule() {
    let status = following::item_status(&[], URL, &Picks::new(), EP2, Some("rule \"Harbor\""), 10);
    assert!(status.will_download && !status.followed);
    assert!(status.text.contains("rule \"Harbor\""), "{}", status.text);
}

#[test]
fn followed_show_downloads_newer_episodes_only() {
    let (store, id) = store();
    let cache = vec![pixeltorrent::store::CachedEntry {
        title: EP1.to_owned(),
        link: "magnet:?xt=1".to_owned(),
        time: 1,
        key: EP1.to_owned(),
    }];
    store.save_entry_cache(&id, &cache).unwrap();
    following::follow(&store, &id, "Quiet Harbor", 100).unwrap();
    let series = store.load_series().unwrap();
    let picks = Picks::new();

    let newer = following::item_status(&series, URL, &picks, EP2, None, 200);
    assert!(newer.followed && newer.will_download, "{}", newer.text);
    assert!(newer.series_id.is_some());

    let old = following::item_status(&series, URL, &picks, EP1, None, 200);
    assert!(old.followed && !old.will_download, "{}", old.text);
}

#[test]
fn feed_without_filter_or_rules_matches_nothing() {
    let feed = Feed::new(URL, "");
    assert_eq!(rules::matching_rule_name(&[], &feed, EP1), None);
    let filtered = Feed::new(URL, "harbor");
    assert!(rules::matching_rule_name(&[], &filtered, EP1).is_some());
    let _unused: Option<DownloadRule> = None;
}
