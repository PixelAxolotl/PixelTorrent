#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::search_entries;
use pixeltorrent::rss::{fetch_candidates, fetch_one, Http};
use pixeltorrent::store::{CachedEntry, Feed, Store};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(100);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-s5-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

const ITEM_DATE: &str = "Mon, 01 Jan 2024 00:00:00 GMT";
const ITEM_TS: u64 = 1_704_067_200;
const NOW: u64 = 1_800_000_000;

#[derive(Default)]
struct FakeHttp {
    pages: HashMap<String, String>,
}

impl Http for FakeHttp {
    fn fetch(&self, url: &str) -> Result<String, String> {
        self.pages.get(url).cloned().ok_or_else(|| "404".to_owned())
    }
}

fn item(title: &str, link: &str) -> String {
    format!("<item><guid>{link}</guid><title>{title}</title><link>{link}</link><pubDate>{ITEM_DATE}</pubDate></item>")
}

fn channel(items: &str) -> String {
    format!("<rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>")
}

fn seeded_feed(store: &Store) -> Feed {
    let mut feed = Feed::new("http://example.com/f", "foo");
    feed.last_seen = Some(1_700_000_000);
    store.add_feed(&feed).unwrap();
    feed
}

#[test]
fn cache_keeps_non_matching_items() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let feed = seeded_feed(&store);
    let mut http = FakeHttp::default();
    http.pages.insert(
        feed.url.clone(),
        channel(&format!(
            "{}{}",
            item("foo bar", "magnet:?xt=urn:btih:aa01"),
            item("unrelated show", "magnet:?xt=urn:btih:bb02"),
        )),
    );
    let fetched = fetch_one(&http, &feed, NOW).unwrap();
    assert_eq!(fetched.fresh.len(), 1);
    assert_eq!(fetched.all.len(), 2);
    let entries: Vec<CachedEntry> = fetched
        .all
        .iter()
        .map(|l| CachedEntry {
            title: l.title.clone(),
            link: l.link.clone(),
            time: l.time,
            key: l.key.clone(),
        })
        .collect();
    store.save_entry_cache(&feed.id, &entries).unwrap();
    let back = store.load_entry_cache(&feed.id).unwrap();
    assert_eq!(back.len(), 2);
    assert!(back.iter().any(|e| e.title == "unrelated show"));
}

#[test]
fn cache_caps_at_the_limit_evicting_oldest() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let feed = Feed::new("http://example.com/g", "");
    store.add_feed(&feed).unwrap();
    let entries: Vec<CachedEntry> = (0..3050u64)
        .map(|i| CachedEntry {
            title: format!("ep {i}"),
            link: format!("magnet:?xt=urn:btih:{i:04x}"),
            time: 1_000 + i,
            key: format!("k{i}"),
        })
        .collect();
    store.save_entry_cache(&feed.id, &entries).unwrap();
    let back = store.load_entry_cache(&feed.id).unwrap();
    assert_eq!(back.len(), pixeltorrent::store::ENTRY_CACHE_CAP);
    assert!(back.iter().all(|e| e.time >= 1_050));
    assert!(back.iter().any(|e| e.time == 4_049));
}

#[test]
fn cache_write_failure_does_not_fail_poll() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let feed = seeded_feed(&store);
    let mut http = FakeHttp::default();
    http.pages.insert(
        feed.url.clone(),
        channel(&item("foo bar", "magnet:?xt=urn:btih:aa01")),
    );
    // Poison the cache file path: a directory where search_cache.json goes.
    std::fs::create_dir_all(dir.join("search_cache.json")).unwrap();
    let (links, errors) = fetch_candidates(&store, &http, NOW).unwrap();
    assert_eq!(links.len(), 1);
    assert!(
        errors.iter().any(|(id, _)| id == &feed.id),
        "cache failure recorded, got: {errors:?}"
    );
}

#[test]
fn empty_query_returns_nothing() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let feed = seeded_feed(&store);
    store
        .save_entry_cache(
            &feed.id,
            &[CachedEntry {
                title: "foo bar".to_owned(),
                link: "magnet:?xt=urn:btih:aa01".to_owned(),
                time: ITEM_TS,
                key: "k1".to_owned(),
            }],
        )
        .unwrap();
    assert!(search_entries(&store, "").unwrap().is_empty());
    assert!(search_entries(&store, "   ").unwrap().is_empty());
}

#[test]
fn results_newest_first_across_feeds() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let a = Feed::new("http://example.com/a", "");
    let b = Feed::new("http://example.com/b", "");
    store.add_feed(&a).unwrap();
    store.add_feed(&b).unwrap();
    store
        .save_entry_cache(
            &a.id,
            &[CachedEntry {
                title: "old foo".to_owned(),
                link: "magnet:?xt=urn:btih:aa01".to_owned(),
                time: 1_000,
                key: "k1".to_owned(),
            }],
        )
        .unwrap();
    store
        .save_entry_cache(
            &b.id,
            &[
                CachedEntry {
                    title: "new foo".to_owned(),
                    link: "magnet:?xt=urn:btih:bb02".to_owned(),
                    time: 2_000,
                    key: "k2".to_owned(),
                },
                CachedEntry {
                    title: "unrelated".to_owned(),
                    link: "magnet:?xt=urn:btih:cc03".to_owned(),
                    time: 3_000,
                    key: "k3".to_owned(),
                },
            ],
        )
        .unwrap();
    let got = search_entries(&store, "FOO").unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].title, "new foo");
    assert_eq!(got[1].title, "old foo");
}
