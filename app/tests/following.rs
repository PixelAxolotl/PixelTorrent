use pixeltorrent::commands;
use pixeltorrent::following::{self, Picks};
use pixeltorrent::rss::{self, Http};
use pixeltorrent::series::{evaluate_candidate, JobAction};
use pixeltorrent::store::{CachedEntry, Store};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Xml(String);

impl Http for Xml {
    fn fetch(&self, _url: &str) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

fn feed_xml(titles: &[&str]) -> Xml {
    let items: String = titles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "<item><title>{t}</title><guid>{t}</guid>\
                 <link>magnet:?xt=urn:btih:{i:040}</link></item>"
            )
        })
        .collect();
    Xml(format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>t</title>{items}</channel></rss>"
    ))
}

const URL: &str = "https://example.test/rss";
const EP1: &str = "[Sub] Quiet Harbor - 01 [1080p]";
const EP2: &str = "[Sub] Quiet Harbor - 02 [1080p]";
const OTHER: &str = "[Sub] Quiet Harbor Stories - 02 [1080p]";

fn entry(title: &str) -> CachedEntry {
    CachedEntry {
        title: title.to_owned(),
        link: format!("magnet:?xt={title}"),
        time: 1,
        key: title.to_owned(),
    }
}

fn store() -> (Store, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-following-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed_subscription(&store, URL, "").unwrap();
    (store, id)
}

#[test]
fn feed_without_a_filter_lists_everything_and_downloads_nothing() {
    let (store, id) = store();
    let http = feed_xml(&[EP1, "Linux install image"]);
    let (first, _) = rss::fetch_candidates(&store, &http, 100).unwrap();
    let (second, _) = rss::fetch_candidates(&store, &http, 200).unwrap();
    assert!(first.is_empty() && second.is_empty());
    assert_eq!(store.load_entry_cache(&id).unwrap().len(), 2);
}

#[test]
fn followed_show_downloads_the_followed_episode_and_newer_ones() {
    let (store, id) = store();
    rss::fetch_candidates(&store, &feed_xml(&[EP1]), 100).unwrap();
    following::follow(&store, &id, "Quiet Harbor", 100).unwrap();

    let (links, _) = rss::fetch_candidates(&store, &feed_xml(&[EP1, EP2, OTHER]), 200).unwrap();
    let series = store.load_series().unwrap().remove(0);
    let actions: Vec<(&str, JobAction)> = links
        .iter()
        .map(|l| {
            (
                l.title.as_str(),
                evaluate_candidate(&series, &l.title, 200).action,
            )
        })
        .collect();
    assert!(actions.contains(&(EP2, JobAction::Add)), "{actions:?}");
    assert!(!actions.iter().any(|(t, _)| *t == OTHER), "{actions:?}");
    // The episode it was followed on is not skipped any more.
    assert!(actions.contains(&(EP1, JobAction::Add)), "{actions:?}");
}

#[test]
fn shows_are_grouped_and_leftovers_can_be_picked() {
    let (store, id) = store();
    let entries = vec![entry(EP1), entry(EP2), entry("Harbor special edition")];
    let grouped = following::group_shows(&entries, &[], URL, &Picks::new());
    assert_eq!(grouped.shows.len(), 1);
    assert_eq!(
        following::episode_summary(&grouped.shows[0].episodes),
        "Episodes 1 to 2"
    );
    assert_eq!(grouped.unrecognised.len(), 1);

    store.save_entry_cache(&id, &entries).unwrap();
    following::follow(&store, &id, "Quiet Harbor", 1).unwrap();
    following::pick_show(&store, "Harbor special edition", "Quiet Harbor").unwrap();
    let grouped = following::group_shows(
        &entries,
        &store.load_series().unwrap(),
        URL,
        &store.load_picks().unwrap(),
    );
    assert!(grouped.unrecognised.is_empty());
    assert_eq!(grouped.shows.len(), 1);
    assert_eq!(grouped.shows[0].items, 3);
    assert!(grouped.shows[0].followed);
}

#[test]
fn show_episode_summary_lists_only_real_ranges() {
    use following::episode_summary;
    assert_eq!(
        episode_summary(&[(Some(1), 1), (Some(1), 2), (Some(1), 3), (Some(1), 5)]),
        "Season 1, episodes 1 to 3, 5"
    );
    assert_eq!(
        episode_summary(&[(None, 5), (None, 1), (None, 2), (None, 2), (None, 3)]),
        "Episodes 1 to 3, 5"
    );
    assert_eq!(
        episode_summary(&[(None, 1), (None, 2), (None, 4), (None, 5), (None, 7)]),
        "Episodes 1 to 2, 4 to 5, 7"
    );
    assert_eq!(episode_summary(&[(None, 5)]), "Episode 5");
    assert_eq!(episode_summary(&[(Some(2), 3)]), "Season 2, episode 3");
}

#[test]
fn unfollow_keeps_the_show_but_stops_it() {
    let (store, id) = store();
    let series = following::follow(&store, &id, "Quiet Harbor", 1).unwrap();
    following::unfollow(&store, &series).unwrap();
    assert!(!store.load_series().unwrap()[0].monitored);
}

#[test]
fn quality_choice_sets_a_ceiling() {
    let (store, id) = store();
    let mut feed = store.load_feeds().unwrap().remove(0);
    feed.follow_quality = "720p".to_owned();
    store.add_feed(&feed).unwrap();
    following::follow(&store, &id, "Quiet Harbor", 1).unwrap();
    let series = store.load_series().unwrap().remove(0);
    assert_eq!(
        evaluate_candidate(&series, EP1, 2).reason,
        "above-max-resolution"
    );
    assert!(series.folder.ends_with("Quiet Harbor"), "{}", series.folder);
}

#[test]
fn search_groups_releases_and_puts_the_best_first() {
    let hits = vec![
        entry("[A] Quiet Harbor - 02 [720p]"),
        entry("[B] Quiet Harbor - 02 [1080p]"),
        entry(EP1),
    ];
    let groups = following::search_groups(&hits, &Picks::new());
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].releases.len(), 2);
    assert!(groups[0].releases[0].title.contains("1080p"));
    assert!(following::pick_reason(&groups[0].releases[0].title, 2).contains("of 2"));
}

#[test]
fn folder_names_are_safe() {
    assert_eq!(following::safe_folder_name("Re: Zero?/.."), "Re Zero");
}
