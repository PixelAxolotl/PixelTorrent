//! Names and seasons of a followed show (PT-23, PT-24).
use pixeltorrent::following::{self, FollowOptions};
use pixeltorrent::series::{evaluate_candidate, parse_seasons, JobAction, SeasonFilter, Series};
use pixeltorrent::store::{series_id_for, CachedEntry, Store};
use pixeltorrent::{commands, show_settings};
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.test/rss";

fn fresh_store() -> (Store, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-show-settings-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed_subscription(&store, URL, "").unwrap();
    (store, id)
}

fn cache(store: &Store, feed_id: &str, titles: &[&str]) {
    let entries: Vec<CachedEntry> = titles
        .iter()
        .enumerate()
        .map(|(i, title)| CachedEntry {
            title: (*title).to_owned(),
            link: format!("magnet:?xt=urn:btih:{:040}", i + 1),
            time: i as u64 + 1,
            key: (*title).to_owned(),
        })
        .collect();
    store.save_entry_cache(feed_id, &entries).unwrap();
}

fn show(store: &Store, title: &str) -> String {
    let mut series = Series::new(&series_id_for(title), title);
    series.exact = true;
    series.feed_urls = vec![URL.to_owned()];
    store.upsert_series(&series).unwrap();
    series.id
}

fn only(seasons: &[u32], unnumbered: bool) -> SeasonFilter {
    SeasonFilter {
        only: seasons.to_vec(),
        unnumbered,
    }
}

#[test]
fn season_lists_parse() {
    assert_eq!(parse_seasons(""), Some(vec![]));
    assert_eq!(parse_seasons("S2"), Some(vec![2]));
    assert_eq!(parse_seasons("3-5, 1, 3"), Some(vec![1, 3, 4, 5]));
    for bad in ["two", "0", "3-1", "1-", "-2", "1-5000000"] {
        assert_eq!(parse_seasons(bad), None, "{bad}");
    }
}

#[test]
fn only_chosen_seasons_download() {
    let mut series = Series::new("harbor", "Harbor");
    series.seasons = only(&[2], false);
    let judge = |title: &str| evaluate_candidate(&series, title, 0);
    assert_eq!(judge("Harbor S02E01 1080p").action, JobAction::Add);
    assert_eq!(judge("Harbor S01E01 1080p").reason, "season-not-followed");
    assert_eq!(judge("Harbor - 05 1080p").reason, "no-season-number");
    assert_eq!(judge("Harbor S02 Complete").action, JobAction::Add);
    assert_eq!(judge("Harbor S01 Complete").reason, "season-not-followed");

    series.seasons.unnumbered = true;
    assert_eq!(
        evaluate_candidate(&series, "Harbor - 05 1080p", 0).action,
        JobAction::Add
    );
    // Old files load with no restriction.
    let old: Series = serde_json::from_str(r#"{"id":"a","title":"A"}"#).unwrap();
    assert_eq!(old.seasons, SeasonFilter::default());
}

#[test]
fn follow_dialog_seasons_limit_the_preview_and_are_saved() {
    let (store, feed) = fresh_store();
    cache(
        &store,
        &feed,
        &["Harbor S01E01 1080p", "Harbor S02E01 1080p"],
    );
    let opts = FollowOptions {
        seasons: Some(only(&[2], false)),
        ..Default::default()
    };
    let (id, preview) = commands::confirm_follow(&store, &feed, "Harbor", "", &opts, 100).unwrap();
    assert_eq!((preview.download_count, preview.skipped_seasons), (1, 1));
    let series = store.load_series().unwrap();
    let saved = series.iter().find(|s| s.id == id).unwrap();
    assert_eq!(saved.seasons.only, [2]);
    assert_eq!(saved.follow_queue.len(), 1);
}

#[test]
fn preview_shows_what_new_names_would_match_without_saving() {
    let (store, feed) = fresh_store();
    cache(
        &store,
        &feed,
        &[
            "[Sub] Sousou no Frieren - 01 [1080p]",
            "[Sub] Frieren - 02 [1080p]",
            "[Sub] Other Show - 01 [1080p]",
        ],
    );
    let id = show(&store, "Frieren");
    let names = vec!["Sousou no Frieren".to_owned()];
    let preview = show_settings::preview(&store, &id, &names, &Default::default()).unwrap();
    assert_eq!((preview.taken, preview.skipped), (2, 0));
    assert!(preview.conflicts.is_empty());
    assert!(store.load_series().unwrap()[0].aliases.is_empty());

    let preview = show_settings::preview(&store, &id, &names, &only(&[2], false)).unwrap();
    assert_eq!(
        (preview.taken, preview.skipped, preview.unnumbered),
        (0, 2, 2)
    );
}

#[test]
fn a_name_shared_with_another_show_is_reported() {
    let (store, _) = fresh_store();
    let id = show(&store, "Attack on Titan");
    show(&store, "AoT");
    let preview =
        show_settings::preview(&store, &id, &["aot".to_owned()], &Default::default()).unwrap();
    assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
    assert!(preview.conflicts[0].contains("AoT"));
}

#[test]
fn saving_cleans_names_and_a_removed_pick_stays_removed() {
    let (store, feed) = fresh_store();
    let id = show(&store, "Harbor");
    following::pick_show(&store, "Quiet Port - 01", "Harbor").unwrap();
    let names: Vec<String> = ["  Port Town ", "port town", "harbor", ""]
        .into_iter()
        .map(str::to_owned)
        .collect();
    show_settings::save(&store, &id, &names, &only(&[1], true)).unwrap();
    let saved = &store.load_series().unwrap()[0];
    assert_eq!(saved.aliases, ["Port Town"]);
    assert_eq!(saved.seasons, only(&[1], true));
    assert!(store.load_picks().unwrap().is_empty());
    // Following again must not bring the removed name back.
    following::follow(&store, &feed, "Harbor", 0).unwrap();
    assert_eq!(store.load_series().unwrap()[0].aliases, ["Port Town"]);
}
