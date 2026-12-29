#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::rss::{commit_feed, fetch_error_message, poll_feeds, Http};
use pixeltorrent::store::{Feed, Store};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-rss-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

const OLD: u64 = 1_700_000_000;
const NOW: u64 = 1_800_000_000;
const ITEM_DATE: &str = "Mon, 01 Jan 2024 00:00:00 GMT";
const ITEM_TS: u64 = 1_704_067_200;

#[derive(Default)]
struct FakeHttp {
    pages: HashMap<String, String>,
    errors: HashMap<String, String>,
}

impl Http for FakeHttp {
    fn fetch(&self, url: &str) -> Result<String, String> {
        if let Some(e) = self.errors.get(url) {
            return Err(e.clone());
        }
        self.pages.get(url).cloned().ok_or_else(|| "404".to_owned())
    }
}

fn ok_sink(collected: &mut Vec<String>) -> impl FnMut(&str, &str) -> Result<(), String> + '_ {
    |link: &str, _title: &str| -> Result<(), String> {
        collected.push(link.to_owned());
        Ok(())
    }
}

fn item(title: &str, link: &str) -> String {
    format!("<item><guid>{link}</guid><title>{title}</title><link>{link}</link><pubDate>{ITEM_DATE}</pubDate></item>")
}

fn dateless_item(title: &str, link: &str) -> String {
    format!("<item><guid>{link}</guid><title>{title}</title><link>{link}</link></item>")
}

fn channel(items: &str) -> String {
    format!("<rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>")
}

fn feed_with_baseline(store: &Store, url: &str, filter: &str, last_seen: u64) -> String {
    let mut feed = Feed::new(url, filter);
    feed.last_seen = Some(last_seen);
    let id = feed.id.clone();
    store.add_feed(&feed).unwrap();
    id
}

#[test]
fn match_shapes_case_insensitive() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let id = feed_with_baseline(&store, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&format!(
                "{}{}{}",
                item(
                    "Show S01E01",
                    "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ),
                item(
                    "SHOW special",
                    "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                ),
                item(
                    "other thing",
                    "magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc"
                ),
            )),
        )]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert!(report.errors.is_empty());
    assert_eq!(
        added,
        vec![
            "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned()
        ]
    );
    assert_eq!(report.added.len(), 2);
    let feeds = store.load_feeds().unwrap();
    assert_eq!(
        feeds.iter().find(|f| f.id == id).unwrap().last_seen,
        Some(ITEM_TS)
    );
}

#[test]
fn first_poll_baselines_without_adding() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    store.add_feed(&Feed::new(url, "show")).unwrap();
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert!(added.is_empty());
    assert!(report.added.is_empty());
    let feeds = store.load_feeds().unwrap();
    assert_eq!(feeds[0].last_seen, Some(ITEM_TS));
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
}

#[test]
fn second_poll_adds_nothing_new() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert_eq!(report.added.len(), 1);
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
    assert!(report.errors.is_empty());
}

#[test]
fn same_second_item_added_next_poll() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    store.add_feed(&Feed::new(url, "show")).unwrap();
    let xml_a = channel(&item(
        "Show S01E01",
        "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ));
    let xml_ab = channel(&format!(
        "{}{}",
        item(
            "Show S01E01",
            "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ),
        item(
            "Show S01E02",
            "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        )
    ));
    let http_a = FakeHttp {
        pages: HashMap::from([(url.to_owned(), xml_a)]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http_a, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
    let http_ab = FakeHttp {
        pages: HashMap::from([(url.to_owned(), xml_ab)]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let _report = poll_feeds(&store, &http_ab, NOW, &mut ok_sink(&mut added)).unwrap();
    assert_eq!(
        added,
        vec!["magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned()]
    );
}

#[test]
fn dateless_matching_item_added_once() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&dateless_item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert_eq!(report.added.len(), 1);
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
}

#[test]
fn unsupported_links_skipped() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&format!(
                "{}{}{}{}",
                item("Show page", "https://example.com/page"),
                item("Show file", "https://example.com/f.torrent"),
                item("Show route", "https://nyaa.si/view/2198990/torrent"),
                item(
                    "Show magnet",
                    "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
                ),
            )),
        )]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let _report = poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert_eq!(added.len(), 3);
    assert!(added.iter().all(|l| l != "https://example.com/page"));
    assert!(added
        .iter()
        .any(|l| l == "https://nyaa.si/view/2198990/torrent"));
}

#[test]
fn empty_filter_matches_nothing() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store, url, "", OLD);
    feed_with_baseline(&store, "https://example.com/other", "   ", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
}

#[test]
fn intake_errors_are_reported_not_added() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let id = feed_with_baseline(&store, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| {
        Err::<(), String>("nope".to_owned())
    })
    .unwrap();
    assert!(report.added.is_empty());
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, id);
}

#[test]
fn fetch_error_does_not_stop_other_feeds() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let bad_url = "https://bad.example/rss";
    let good_url = "https://good.example/rss";
    let bad_id = feed_with_baseline(&store, bad_url, "show", OLD);
    feed_with_baseline(&store, good_url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            good_url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        errors: HashMap::from([(bad_url.to_owned(), "timeout".to_owned())]),
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert_eq!(report.added.len(), 1);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, bad_id);
}

#[test]
fn save_error_is_recorded_and_poll_continues() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url_a = "https://a.example/rss";
    let url_b = "https://b.example/rss";
    feed_with_baseline(&store, url_a, "show", OLD);
    feed_with_baseline(&store, url_b, "show", OLD);
    // Read-only files can still be replaced by rename on Unix.
    std::fs::create_dir(dir.join("rss.tmp")).unwrap();
    let http = FakeHttp {
        pages: HashMap::from([
            (
                url_a.to_owned(),
                channel(&item(
                    "Show S01E01",
                    "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                )),
            ),
            (
                url_b.to_owned(),
                channel(&item(
                    "Show S01E02",
                    "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                )),
            ),
        ]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
    assert_eq!(report.errors.len(), 2);
    assert!(report.errors.iter().all(|(_, e)| e.contains("save")));
}

#[test]
fn dateless_feed_baselines_once_then_emits() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    store.add_feed(&Feed::new(url, "show")).unwrap();
    let link_a = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let link_b = "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let http_a = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&dateless_item("Show S01E01", link_a)),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http_a, NOW, &mut |_, _| Ok(())).unwrap();
    assert!(report.added.is_empty());
    let http_ab = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&format!(
                "{}{}",
                dateless_item("Show S01E01", link_a),
                dateless_item("Show S01E02", link_b)
            )),
        )]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http_ab, NOW, &mut ok_sink(&mut added)).unwrap();
    assert!(report.errors.is_empty());
    assert_eq!(added, vec![link_b.to_owned()]);
}

#[test]
fn commit_after_remove_keeps_feed_gone() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let id = feed_with_baseline(&store, url, "show", OLD);
    assert!(store.remove_feed(&id).unwrap());
    let saved = commit_feed(&store, &id, Some(NOW), &["k".to_owned()]).unwrap();
    assert!(!saved);
    assert!(store.load_feeds().unwrap().is_empty());
}

#[test]
fn failed_intake_retries_next_poll() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store, url, "show", OLD);
    let link_a = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&dateless_item("Show S01E01", link_a)),
        )]),
        ..Default::default()
    };
    let report = poll_feeds(&store, &http, NOW, &mut |_, _| Err("boom".to_owned())).unwrap();
    assert!(report.added.is_empty());
    assert_eq!(report.errors.len(), 1);
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert!(report.errors.is_empty());
    assert_eq!(added, vec![link_a.to_owned()]);
}

use pixeltorrent::rss::{parse_episode_spec, title_matches, EpisodeSpec};

#[test]
fn episode_spec_forms() {
    assert_eq!(parse_episode_spec(""), Ok(EpisodeSpec::Any));
    assert_eq!(
        parse_episode_spec("S01E02"),
        Ok(EpisodeSpec::Single { s: Some(1), e: 2 })
    );
    assert_eq!(
        parse_episode_spec("s1e2"),
        Ok(EpisodeSpec::Single { s: Some(1), e: 2 })
    );
    assert_eq!(
        parse_episode_spec("E02"),
        Ok(EpisodeSpec::Single { s: None, e: 2 })
    );
    assert_eq!(
        parse_episode_spec("S01E02-E08"),
        Ok(EpisodeSpec::Range {
            s: Some(1),
            a: 2,
            b: 8
        })
    );
    assert_eq!(
        parse_episode_spec("S01E02-08"),
        Ok(EpisodeSpec::Range {
            s: Some(1),
            a: 2,
            b: 8
        })
    );
    assert_eq!(parse_episode_spec("S01"), Ok(EpisodeSpec::Season(1)));
    assert!(parse_episode_spec("garbage").is_err());
    assert!(parse_episode_spec("S01E02-E01").is_err());
}

#[test]
fn legacy_filter_unchanged_when_new_fields_empty() {
    let feed = Feed::new("https://example.com/rss", "show");
    assert!(title_matches(&feed, "Show S01E01"));
    assert!(title_matches(&feed, "SHOW special"));
    assert!(!title_matches(&feed, "other thing"));
}

#[test]
fn multi_episode_title_matches_overlap() {
    let mut feed = Feed::new("https://example.com/rss", "show");
    feed.episodes = "S01E01-E02".to_owned();
    assert!(title_matches(&feed, "Show S01E02E03"));
    assert!(!title_matches(&feed, "Show S01E05E06"));
}

#[test]
fn invalid_spec_matches_nothing_and_surfaces_error() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let mut feed = Feed::new(url, "show");
    feed.episodes = "garbage".to_owned();
    feed.last_seen = Some(OLD);
    store.add_feed(&feed).unwrap();
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&item(
                "Show S01E01",
                "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )),
        )]),
        ..Default::default()
    };
    let mut added = Vec::new();
    let report = poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert!(added.is_empty());
    assert_eq!(report.errors.len(), 1);
    assert!(
        report.errors[0].1.contains("bad episode spec"),
        "{}",
        report.errors[0].1
    );
}

#[test]
fn must_and_must_not_words() {
    let mut feed = Feed::new("https://example.com/rss", "");
    feed.must = "1080p".to_owned();
    feed.must_not = "CAM, TS".to_owned();
    assert!(title_matches(&feed, "Show S01E01 1080p"));
    assert!(!title_matches(&feed, "Show S01E01 1080p CAM"));
    assert!(!title_matches(&feed, "Show S01E01 720p"));
}

#[test]
fn fetch_all_then_commit_results_matches_poll_feeds() {
    use pixeltorrent::rss::{commit_results, fetch_all};
    let dir_a = fresh_dir();
    let dir_b = fresh_dir();
    let store_a = Store::open(&dir_a).unwrap();
    let store_b = Store::open(&dir_b).unwrap();
    let url = "https://example.com/rss";
    feed_with_baseline(&store_a, url, "show", OLD);
    feed_with_baseline(&store_b, url, "show", OLD);
    let http = FakeHttp {
        pages: HashMap::from([(
            url.to_owned(),
            channel(&format!(
                "{}{}",
                item(
                    "Show S01E01",
                    "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ),
                item(
                    "Show S01E02",
                    "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                ),
            )),
        )]),
        ..Default::default()
    };
    let mut added_a = Vec::new();
    let report = poll_feeds(&store_a, &http, NOW, &mut ok_sink(&mut added_a)).unwrap();
    // Split form: network phase without the store lock, then commit phase.
    let feeds = store_b.load_feeds().unwrap();
    let results = fetch_all(&http, &feeds, NOW);
    let (links, errors) = commit_results(&store_b, &feeds, results, NOW);
    assert!(report.errors.is_empty());
    assert!(errors.is_empty());
    assert_eq!(
        links.iter().map(|l| l.link.clone()).collect::<Vec<_>>(),
        added_a
    );
    assert_eq!(links.len(), report.added.len());
    let snapshot = |store: &Store| {
        store
            .load_feeds()
            .unwrap()
            .into_iter()
            .map(|f| (f.id, f.last_seen, f.seen))
            .collect::<Vec<_>>()
    };
    assert_eq!(snapshot(&store_b), snapshot(&store_a));
}

#[test]
fn forbidden_says_feed_refused_with_url() {
    let url = "https://nyaa.si/?page=rss";
    let msg = fetch_error_message(url, Some(403), "HTTP status client error (403 Forbidden)");
    assert!(msg.contains("refused"), "{msg}");
    assert!(msg.contains(url), "{msg}");
}

#[test]
fn other_fetch_errors_pass_through() {
    let msg = fetch_error_message("https://example.com/feed", Some(404), "not found");
    assert_eq!(msg, "not found");
    let msg = fetch_error_message("https://example.com/feed", None, "connection reset");
    assert_eq!(msg, "connection reset");
}

#[test]
fn a_release_the_feed_still_serves_is_never_forgotten() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let url = "https://example.com/rss";
    let id = feed_with_baseline(&store, url, "show", OLD);
    let link = |n: usize| format!("magnet:?xt=urn:btih:{n:040x}");
    let served: String = (0..600).map(|n| item("Show", &link(n))).collect();
    let http = FakeHttp {
        pages: HashMap::from([(url.to_owned(), channel(&served))]),
        ..Default::default()
    };
    let mut added = Vec::new();
    poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert_eq!(added.len(), 600);
    poll_feeds(&store, &http, NOW, &mut ok_sink(&mut added)).unwrap();
    assert_eq!(added.len(), 600, "nothing comes again");
    // What the feed no longer serves is trimmed to the cap.
    commit_feed(&store, &id, Some(NOW), &["extra".to_owned()]).unwrap();
    let seen = &store.load_feeds().unwrap()[0].seen;
    assert_eq!(seen.len(), 500);
    assert_eq!(seen.last().map(String::as_str), Some("extra"));
}
