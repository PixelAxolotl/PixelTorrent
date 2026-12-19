use pixeltorrent::commands::{add_feed_subscription, set_feed_url};
use pixeltorrent::store::Store;

fn store(tag: &str) -> Store {
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-feedurl-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Store::open(&dir).unwrap()
}

#[test]
fn url_edit_keeps_id_name_and_seen() {
    let s = store("a");
    let id = add_feed_subscription(&s, "https://a.example/rss", "Show").unwrap();
    let mut f = s.load_feeds().unwrap().remove(0);
    f.seen = vec!["k1".into()];
    s.save_feeds(&[f]).unwrap();
    set_feed_url(&s, &id, " https://b.example/rss ").unwrap();
    let f = s.load_feeds().unwrap().remove(0);
    assert_eq!(f.id, id);
    assert_eq!(f.url, "https://b.example/rss");
    assert_eq!(f.name, "Show");
    assert_eq!(f.seen, vec!["k1".to_string()]);
}

#[test]
fn url_edit_rejects_bad_duplicate_and_unknown() {
    let s = store("b");
    let a = add_feed_subscription(&s, "https://a.example/rss", "").unwrap();
    add_feed_subscription(&s, "https://b.example/rss", "").unwrap();
    assert!(set_feed_url(&s, &a, "ftp://x").is_err());
    assert!(set_feed_url(&s, &a, "https://b.example/rss").is_err());
    assert_eq!(
        set_feed_url(&s, "nope", "https://c.example/")
            .unwrap_err()
            .code,
        "not_found"
    );
}
