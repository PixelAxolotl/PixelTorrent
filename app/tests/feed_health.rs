//! What each refresh of a feed records, and how it reads later.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::feed_health::{FeedHealth, State};
use pixeltorrent::rss::{self, commit_results, fetch_all, Http};
use pixeltorrent::store::{Feed, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;
const URL: &str = "https://example.com/rss?token=secret";

fn fresh_store() -> (Store, PathBuf) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-feed-health-{}-{id}",
        std::process::id()
    ));
    temp::prepare(&dir);
    (Store::open(&dir).unwrap(), dir)
}

struct Page(Result<String, String>);

impl Http for Page {
    fn fetch(&self, _url: &str) -> Result<String, String> {
        self.0.clone()
    }
}

fn page(titles: &[&str]) -> Page {
    let items: String = titles
        .iter()
        .map(|t| {
            format!("<item><title>{t}</title><guid>{t}</guid><link>magnet:?xt=urn:btih:{t}</link></item>")
        })
        .collect();
    Page(Ok(format!(
        "<rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>"
    )))
}

fn failing(message: &str) -> Page {
    Page(Err(message.to_owned()))
}

fn poll(store: &Store, http: &Page, now: u64) -> FeedHealth {
    let feeds = store.load_feeds().unwrap();
    commit_results(store, &feeds, fetch_all(http, &feeds, now), now);
    health(store)
}

fn health(store: &Store) -> FeedHealth {
    let id = store.load_feeds().unwrap()[0].id.clone();
    store
        .load_feed_health()
        .unwrap()
        .remove(&id)
        .unwrap_or_default()
}

fn store_with_feed() -> Store {
    let (store, _) = fresh_store();
    store.add_feed(&Feed::new(URL, "")).unwrap();
    store
}

#[test]
fn a_refresh_without_new_releases_is_not_a_failed_one() {
    let store = store_with_feed();
    assert_eq!(health(&store).state(NOW), State::NotChecked);

    let first = poll(&store, &page(&["a", "b"]), NOW);
    assert_eq!((first.ok_at, first.new_count), (NOW, 2));
    assert_eq!(first.state(NOW), State::Working);

    let quiet = poll(&store, &page(&["a", "b"]), NOW + 300);
    assert_eq!((quiet.ok_at, quiet.new_count), (NOW + 300, 0));
    assert_eq!(quiet.new_at, NOW, "the last new release stays known");
    assert_eq!(quiet.state(NOW + 300), State::Working);

    let broken = poll(&store, &failing("HTTP 500"), NOW + 600);
    assert_eq!(broken.ok_at, NOW + 300, "a failure is not a refresh");
    assert_eq!(broken.state(NOW + 600), State::Failing(1));

    let more = poll(&store, &page(&["a", "b", "c"]), NOW + 900);
    assert_eq!((more.new_count, more.new_at), (1, NOW + 900));
    assert_eq!(more.state(NOW + 900), State::Working);
    assert_eq!(more.failures.len(), 1, "the recent failure is still listed");
}

#[test]
fn failures_are_counted_in_a_row_and_only_the_latest_are_kept() {
    let store = store_with_feed();
    for i in 0..12 {
        poll(&store, &failing(&format!("error {i}")), NOW + i);
    }
    let health = health(&store);
    assert_eq!(health.state(NOW + 12), State::Failing(12));
    assert_eq!(health.failures.len(), 5);
    assert_eq!(health.failures[0].error, "error 11", "newest first");
}

#[test]
fn a_feed_that_answers_but_brings_nothing_for_a_month_is_inactive() {
    let store = store_with_feed();
    poll(&store, &page(&["a"]), NOW);
    let health = poll(&store, &page(&["a"]), NOW + 31 * DAY);
    assert_eq!(health.state(NOW + 29 * DAY), State::Working);
    assert_eq!(health.state(NOW + 31 * DAY), State::Inactive(31));
}

#[test]
fn a_feed_empty_from_the_start_becomes_inactive_too() {
    let store = store_with_feed();
    poll(&store, &page(&[]), NOW);
    let health = poll(&store, &page(&[]), NOW + 40 * DAY);
    assert_eq!(health.state(NOW + 40 * DAY), State::Inactive(40));
}

#[test]
fn waiting_for_the_vpn_is_no_failure_of_the_feed() {
    let store = store_with_feed();
    let health = poll(&store, &failing(rss::WAITING_FOR_VPN), NOW);
    assert_eq!(health.state(NOW), State::NotChecked);
}

#[test]
fn the_address_with_its_token_is_not_copied_into_the_record() {
    let store = store_with_feed();
    for message in [
        format!("error sending request for url ({URL})"),
        format!("feed refused the request (HTTP 403) for {URL}"),
    ] {
        let health = poll(&store, &failing(&message), NOW);
        let kept = &health.failures[0].error;
        assert!(!kept.contains("secret"), "{kept}");
        assert!(message.starts_with(kept.as_str()), "{kept}");
    }
}

#[test]
fn a_removed_feed_leaves_no_record() {
    let store = store_with_feed();
    store
        .add_feed(&Feed::new("https://example.org/other", ""))
        .unwrap();
    let feeds = store.load_feeds().unwrap();
    let http = page(&["a"]);
    commit_results(&store, &feeds, fetch_all(&http, &feeds, NOW), NOW);
    assert_eq!(store.load_feed_health().unwrap().len(), 2);
    store.remove_feed(&feeds[1].id).unwrap();
    let feeds = store.load_feeds().unwrap();
    commit_results(&store, &feeds, fetch_all(&http, &feeds, NOW), NOW);
    let kept: Vec<String> = store.load_feed_health().unwrap().into_keys().collect();
    assert_eq!(kept, [feeds[0].id.clone()]);
}
