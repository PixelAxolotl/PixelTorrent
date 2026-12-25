use pixeltorrent::commands;
use pixeltorrent::following::FollowOptions;
use pixeltorrent::store::{CachedEntry, Store};
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.test/rss";
const HEVC: &str = "[Sub] Quiet Harbor - 01 [1080p HEVC]";
const AVC: &str = "[Sub] Quiet Harbor - 01 [1080p H.264]";
const AVC2: &str = "[Sub] Quiet Harbor - 02 [1080p H.264]";

fn fresh_store() -> (Store, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-follow-codec-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed_subscription(&store, URL, "").unwrap();
    (store, id)
}

fn seed(store: &Store, feed_id: &str, titles: &[(&str, u64)]) {
    let entries: Vec<CachedEntry> = titles
        .iter()
        .map(|(t, time)| CachedEntry {
            title: (*t).to_owned(),
            link: format!("magnet:?xt=urn:btih:{:040}", time),
            time: *time,
            key: (*t).to_owned(),
        })
        .collect();
    store.save_entry_cache(feed_id, &entries).unwrap();
}

fn with_codec(codec: Option<&str>) -> FollowOptions {
    FollowOptions {
        seasons: None,
        codec: codec.map(str::to_owned),
        ..Default::default()
    }
}

fn downloads(p: &pixeltorrent::following::FollowPreview) -> Vec<String> {
    p.rows
        .iter()
        .filter(|r| r.will_download)
        .map(|r| r.title.clone())
        .collect()
}

// The newer AVC release would normally win the tie; the preference flips it.
fn both(store: &Store, id: &str) {
    seed(store, id, &[(HEVC, 10), (AVC, 20)]);
}

#[test]
fn preferred_codec_wins_when_both_exist_and_says_why_the_other_lost() {
    let (store, id) = fresh_store();
    both(&store, &id);
    let p = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "",
        &with_codec(Some("HEVC")),
        1000,
    )
    .unwrap();
    assert_eq!(downloads(&p), vec![HEVC.to_owned()]);
    let lost = p.rows.iter().find(|r| r.title == AVC).unwrap();
    assert!(!lost.will_download);
    assert_eq!(lost.reason, "codec-preference-lost");
    assert!(
        pixeltorrent::decisions::explain_reason(&lost.reason, AVC, None, Some("Quiet Harbor"))
            .contains("preferred codec")
    );
}

#[test]
fn preview_and_confirm_agree_and_the_series_stores_the_preference() {
    let (store, id) = fresh_store();
    both(&store, &id);
    let opts = with_codec(Some("HEVC"));
    let p = commands::preview_follow(&store, &id, "Quiet Harbor", "", &opts, 1000).unwrap();
    let (sid, confirmed) =
        commands::confirm_follow(&store, &id, "Quiet Harbor", "", &opts, 1000).unwrap();
    assert_eq!(downloads(&p), downloads(&confirmed));
    let series = store.load_series().unwrap();
    let s = series.iter().find(|s| s.id == sid).unwrap();
    assert_eq!(s.profile.preferred_codec, "HEVC");
    assert!(s.profile.video_codec.is_empty(), "never a hard filter");
    let queued: Vec<String> = s.follow_queue.iter().map(|r| r.title.clone()).collect();
    assert_eq!(queued, downloads(&p));
    assert_eq!(queued, vec![HEVC.to_owned()]);
}

#[test]
fn no_preference_keeps_the_old_behaviour() {
    let (store, id) = fresh_store();
    both(&store, &id);
    let none =
        commands::preview_follow(&store, &id, "Quiet Harbor", "", &with_codec(None), 1000).unwrap();
    assert_eq!(downloads(&none), vec![AVC.to_owned()]);
    assert!(none
        .rows
        .iter()
        .all(|r| r.reason != "codec-preference-lost"));
    let default = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "",
        &FollowOptions::default(),
        1000,
    )
    .unwrap();
    assert_eq!(downloads(&default), downloads(&none));
    // Following from a release still inherits its codec as before.
    let (sid, _) = commands::confirm_follow(
        &store,
        &id,
        "Quiet Harbor",
        HEVC,
        &FollowOptions::default(),
        1000,
    )
    .unwrap();
    let s = store
        .load_series()
        .unwrap()
        .into_iter()
        .find(|s| s.id == sid)
        .unwrap();
    assert_eq!(s.profile.preferred_codec, "HEVC");
}

#[test]
fn an_episode_only_in_the_other_codec_still_downloads() {
    let (store, id) = fresh_store();
    seed(&store, &id, &[(HEVC, 10), (AVC2, 20)]);
    let p = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "",
        &with_codec(Some("HEVC")),
        1000,
    )
    .unwrap();
    let mut got = downloads(&p);
    got.sort();
    let mut want = vec![HEVC.to_owned(), AVC2.to_owned()];
    want.sort();
    assert_eq!(got, want);
    assert!(p.rows.iter().all(|r| r.reason != "codec-preference-lost"));
}

#[test]
fn old_series_json_without_the_preference_loads() {
    let p = pixeltorrent::series::QualityProfile::default();
    let mut v = serde_json::to_value(&p).unwrap();
    v.as_object_mut().unwrap().remove("preferred_codec");
    let back: pixeltorrent::series::QualityProfile = serde_json::from_value(v).unwrap();
    assert!(back.preferred_codec.is_empty());
}
