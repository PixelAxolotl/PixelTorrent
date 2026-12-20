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
    assert!(
        status.text.contains("Follow Quiet Harbor"),
        "{}",
        status.text
    );
}

#[test]
fn rule_match_names_the_rule() {
    let status = following::item_status(&[], URL, &Picks::new(), EP2, Some("rule \"Harbor\""), 10);
    assert!(status.will_download && !status.followed);
    assert!(status.text.contains("rule \"Harbor\""), "{}", status.text);
}

#[test]
fn followed_show_downloads_every_cached_episode() {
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

    // The episode it was followed on and earlier ones download too.
    let old = following::item_status(&series, URL, &picks, EP1, None, 200);
    assert!(old.followed && old.will_download, "{}", old.text);
}

#[test]
fn follow_flags_a_backfill_that_hands_back_cached_releases_once() {
    let (store, id) = store();
    let entry = |t: &str| pixeltorrent::store::CachedEntry {
        title: t.to_owned(),
        link: format!("magnet:?xt={t}"),
        time: 1,
        key: t.to_owned(),
    };
    let cache = vec![entry(EP1), entry(EP2), entry("Other Show - 03 [1080p]")];
    store.save_entry_cache(&id, &cache).unwrap();
    following::follow(&store, &id, "Quiet Harbor", 100).unwrap();

    let mut series = store.load_series().unwrap();
    assert!(series[0].backfill);
    let feeds = store.load_feeds().unwrap();
    let caches = store.load_all_entry_caches().unwrap();
    let (links, cleared) =
        pixeltorrent::series_poll::backfill_links(&mut series, &feeds, &caches, &[]);
    let mut titles: Vec<&str> = links.iter().map(|l| l.title.as_str()).collect();
    titles.sort();
    assert_eq!(titles, vec![EP1, EP2]);
    assert_eq!(cleared, vec![0]);
    assert!(!series[0].backfill);

    // A second pass has nothing left to hand back.
    let (again, _) = pixeltorrent::series_poll::backfill_links(&mut series, &feeds, &caches, &[]);
    assert!(again.is_empty());
}

#[test]
fn editing_a_followed_show_changes_future_settings_only() {
    let (store, id) = store();
    let sid = following::follow(&store, &id, "Quiet Harbor", 100).unwrap();
    following::edit_series(
        &store,
        &sid,
        &following::SeriesEdit {
            max_resolution: "720p".into(),
            video_codec: "HEVC".into(),
            codec_strict: true,
            folder: "D:/Anime/Harbor".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let s = store.load_series().unwrap().remove(0);
    assert_eq!(s.profile.max_resolution, "720p");
    assert_eq!(s.profile.video_codec, "HEVC");
    assert_eq!(s.folder, "D:/Anime/Harbor");
    following::set_monitored(&store, &sid, false).unwrap();
    assert!(!store.load_series().unwrap()[0].monitored);
}

#[test]
fn entry_cache_keeps_far_more_than_the_live_feed_window() {
    let (store, id) = store();
    let many: Vec<pixeltorrent::store::CachedEntry> = (0..1000)
        .map(|n| pixeltorrent::store::CachedEntry {
            title: format!("Show - {n:03}"),
            link: format!("magnet:?xt={n}"),
            time: n,
            key: format!("k{n}"),
        })
        .collect();
    store.save_entry_cache(&id, &many).unwrap();
    assert_eq!(store.load_entry_cache(&id).unwrap().len(), 1000);
}

#[test]
fn feed_without_filter_or_rules_matches_nothing() {
    let feed = Feed::new(URL, "");
    assert_eq!(rules::matching_rule_name(&[], &feed, EP1), None);
    let filtered = Feed::new(URL, "harbor");
    assert!(rules::matching_rule_name(&[], &filtered, EP1).is_some());
    let _unused: Option<DownloadRule> = None;
}

#[test]
fn followed_shows_saved_with_a_whole_release_title_get_the_show_name_back() {
    let (store, id) = store();
    following::follow(
        &store,
        &id,
        "Quiet Harbor S01E11 1080p UNCENSORED OV WEB-DL AAC2 0 H 264 Minato, English-Sub",
        100,
    )
    .unwrap();
    assert_eq!(following::clean_series_titles(&store).unwrap(), 1);
    assert_eq!(store.load_series().unwrap()[0].title, "Quiet Harbor");
    // Already clean names are left alone.
    assert_eq!(following::clean_series_titles(&store).unwrap(), 0);
}

#[test]
fn following_from_a_release_starts_with_its_format() {
    let (store, id) = store();
    let release = "[ToonsHub] Quiet Harbor S01E11 1080p UNCENSORED OV WEB-DL AAC2.0 H.264";
    let sid = following::follow_release(&store, &id, "Quiet Harbor", release, 100).unwrap();
    let p = store.load_series().unwrap().remove(0).profile;
    assert_eq!(p.version, "OV");
    assert_eq!(p.video_codec, "");
    assert_eq!(p.preferred_codec, "H.264");
    assert_eq!(p.audio_codec, "AAC");
    assert_eq!(p.preferred_channels, "2.0");
    assert_eq!(p.source, "WEB-DL");
    assert_eq!(p.max_resolution, "1080p");
    // Following again from another release keeps what the user has.
    following::follow_release(
        &store,
        &id,
        "Quiet Harbor",
        "Quiet Harbor S01E12 720p HEVC",
        200,
    )
    .unwrap();
    let again = store.load_series().unwrap().remove(0);
    assert_eq!(again.id, sid);
    assert_eq!(again.profile.preferred_codec, "H.264");
}
