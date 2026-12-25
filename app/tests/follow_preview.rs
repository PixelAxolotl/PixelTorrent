use pixeltorrent::commands;
use pixeltorrent::following::{self, FollowOptions};
use pixeltorrent::series::{evaluate_candidate, FollowStart, JobAction, QualityProfile, Series};
use pixeltorrent::store::{CachedEntry, Store};
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.test/rss";

fn fresh_store() -> (Store, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-follow-preview-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let id = commands::add_feed_subscription(&store, URL, "").unwrap();
    (store, id)
}

fn entry(title: &str, time: u64) -> CachedEntry {
    CachedEntry {
        title: title.to_owned(),
        link: format!("magnet:?xt=urn:btih:{:040}", time),
        time,
        key: title.to_owned(),
    }
}

fn seed(store: &Store, feed_id: &str, entries: &[CachedEntry]) {
    store.save_entry_cache(feed_id, entries).unwrap();
}

fn opts(start: FollowStart, from: Option<(Option<u32>, u32)>) -> FollowOptions {
    FollowOptions {
        per_day: None,
        seasons: None,
        start,
        from,
        codec: None,
    }
}

const EP1: &str = "[Sub] Quiet Harbor - 01 [1080p]";
const EP2: &str = "[Sub] Quiet Harbor - 02 [1080p]";
const EP3: &str = "[Sub] Quiet Harbor - 03 [1080p]";
const EP4: &str = "[Sub] Quiet Harbor - 04 [1080p]";

#[test]
fn starting_episode_box_parses_common_forms() {
    assert_eq!(following::parse_episode_start("3"), Some((None, 3)));
    assert_eq!(following::parse_episode_start("03"), Some((None, 3)));
    assert_eq!(following::parse_episode_start("S01E03"), Some((Some(1), 3)));
    assert_eq!(following::parse_episode_start("s1e3"), Some((Some(1), 3)));
    assert_eq!(following::parse_episode_start("1x03"), Some((Some(1), 3)));
    assert_eq!(following::parse_episode_start(""), None);
    assert_eq!(following::parse_episode_start("abc"), None);
    assert_eq!(following::parse_episode_start("S01E00"), None);
    assert_eq!(following::parse_episode_start("0"), None);
    assert_eq!(following::parse_episode_start("S01"), None);
}

#[test]
fn preview_all_cached_is_read_only_and_lists_every_episode() {
    let (store, id) = fresh_store();
    seed(
        &store,
        &id,
        &[entry(EP1, 10), entry(EP2, 20), entry(EP3, 30)],
    );
    let preview = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        EP3,
        &opts(FollowStart::AllCached, None),
        1000,
    )
    .unwrap();
    assert_eq!(preview.download_count, 3);
    assert_eq!(preview.episode_count, 3);
    assert_eq!(preview.waiting_count, 0);
    assert_eq!(preview.skipped_alternates, 0);
    assert_eq!(preview.rows.len(), 3);
    assert!(preview.rows.iter().all(|r| r.will_download));
    assert!(preview.rows.iter().all(|r| r.action == JobAction::Add));
    assert!(preview.rows.iter().all(|r| r.reason == "new-episode"));
    assert!(preview.summary().contains("3 releases"));
    assert!(preview.summary().contains("3 episodes"));
    // Preview writes nothing.
    assert!(store.load_series().unwrap().is_empty());
}

#[test]
fn from_episode_preview_and_confirm_stage_only_later_releases() {
    let (store, id) = fresh_store();
    seed(
        &store,
        &id,
        &[
            entry(EP1, 10),
            entry(EP2, 20),
            entry(EP3, 30),
            entry(EP4, 40),
        ],
    );
    let options = opts(FollowStart::FromEpisode, Some((None, 3)));
    let preview =
        commands::preview_follow(&store, &id, "Quiet Harbor", EP4, &options, 1000).unwrap();
    assert_eq!(preview.download_count, 2);
    assert_eq!(preview.episode_count, 2);
    assert_eq!(preview.skipped_before_start, 2);
    assert_eq!(preview.skipped_mixed, 0);
    assert_eq!(preview.skipped_alternates, 0);
    let skipped: Vec<&str> = preview
        .rows
        .iter()
        .filter(|r| !r.will_download)
        .map(|r| r.title.as_str())
        .collect();
    assert_eq!(skipped.len(), 2);
    assert!(skipped.contains(&EP1) && skipped.contains(&EP2));
    assert!(preview
        .rows
        .iter()
        .filter(|r| !r.will_download)
        .all(|r| r.reason == "outside-follow-start"));

    let (series_id, confirmed) =
        commands::confirm_follow(&store, &id, "Quiet Harbor", EP4, &options, 1000).unwrap();
    assert_eq!(
        series_id,
        pixeltorrent::store::series_id_for("Quiet Harbor")
    );
    assert_eq!(confirmed.download_count, 2);
    let series = store.load_series().unwrap().remove(0);
    assert!(series.monitored);
    assert!(!series.backfill);
    assert_eq!(series.follow_start, FollowStart::FromEpisode);
    assert_eq!(series.follow_from, Some((0, 3)));
    assert_eq!(series.follow_after, None);
    let queued: Vec<String> = series
        .follow_queue
        .iter()
        .map(|p| p.title.clone())
        .collect();
    assert_eq!(queued.len(), 2);
    assert!(queued.contains(&EP3.to_owned()) && queued.contains(&EP4.to_owned()));

    // The poll worker sees the staged links.
    let feeds = store.load_feeds().unwrap();
    let links =
        pixeltorrent::series_poll::follow_queue_links(&store.load_series().unwrap(), &feeds);
    assert_eq!(links.len(), 2);
    assert!(links.iter().any(|l| l.title == EP3));
    assert!(links.iter().any(|l| l.title == EP4));

    // Later evaluations keep honoring the persisted boundary.
    assert_eq!(
        evaluate_candidate(&series, EP2, 2000).reason,
        "outside-follow-start"
    );
    assert_eq!(
        evaluate_candidate(&series, EP3, 2000).action,
        JobAction::Add
    );
    assert_eq!(
        evaluate_candidate(&series, EP4, 2000).action,
        JobAction::Add
    );
    let new_ep = "[Sub] Quiet Harbor - 05 [1080p]";
    assert_eq!(
        evaluate_candidate(&series, new_ep, 2000).action,
        JobAction::Add
    );
}

#[test]
fn bare_episode_number_resolves_to_the_latest_season() {
    let (store, id) = fresh_store();
    seed(
        &store,
        &id,
        &[
            entry("Quiet Harbor S01E04 1080p", 40),
            entry("Quiet Harbor S01E03 1080p", 30),
            entry("Quiet Harbor S01E02 1080p", 20),
        ],
    );
    let options = opts(FollowStart::FromEpisode, Some((None, 3)));
    let preview = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "Quiet Harbor S01E04 1080p",
        &options,
        1000,
    )
    .unwrap();
    assert_eq!(preview.resolved_from, Some((1, 3)));
    assert_eq!(preview.download_count, 2);
    assert_eq!(preview.skipped_before_start, 1);
    assert_eq!(preview.skipped_mixed, 0);
    assert!(preview
        .rows
        .iter()
        .filter(|r| !r.will_download)
        .all(|r| r.reason == "outside-follow-start"));

    commands::confirm_follow(
        &store,
        &id,
        "Quiet Harbor",
        "Quiet Harbor S01E04 1080p",
        &options,
        1000,
    )
    .unwrap();
    let series = store.load_series().unwrap().remove(0);
    assert_eq!(series.follow_from, Some((1, 3)));
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E02 1080p", 2000).reason,
        "outside-follow-start"
    );
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E03 1080p", 2000).action,
        JobAction::Add
    );
}

#[test]
fn mixed_numbering_is_counted_apart_from_before_start_and_alternates() {
    let (store, id) = fresh_store();
    seed(
        &store,
        &id,
        &[
            entry("Quiet Harbor - 04 [1080p]", 40),
            entry("Quiet Harbor - 03 [1080p]", 30),
        ],
    );
    // Explicit seasonal start on an absolute-numbered show.
    let options = opts(FollowStart::FromEpisode, Some((Some(1), 3)));
    let preview = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "Quiet Harbor - 04 [1080p]",
        &options,
        1000,
    )
    .unwrap();
    assert_eq!(preview.download_count, 0);
    assert_eq!(preview.skipped_mixed, 2);
    assert_eq!(preview.skipped_before_start, 0);
    assert_eq!(preview.skipped_alternates, 0);
    assert!(preview.summary().contains("2 mixed numbering skipped"));
    assert!(!preview.summary().contains("alternate"));
}

#[test]
fn future_only_preview_shows_nothing_and_new_episodes_later_download() {
    let (store, id) = fresh_store();
    seed(
        &store,
        &id,
        &[entry(EP1, 10), entry(EP2, 20), entry(EP3, 30)],
    );
    let options = opts(FollowStart::FutureOnly, None);
    let preview =
        commands::preview_follow(&store, &id, "Quiet Harbor", EP3, &options, 1000).unwrap();
    assert_eq!(preview.download_count, 0);
    assert_eq!(preview.rows.len(), 3);
    assert!(preview.rows.iter().all(|r| !r.will_download));
    assert_eq!(preview.highest_known, Some((None, 3)));

    commands::confirm_follow(&store, &id, "Quiet Harbor", EP3, &options, 1000).unwrap();
    let series = store.load_series().unwrap().remove(0);
    assert_eq!(series.follow_start, FollowStart::FutureOnly);
    assert_eq!(series.follow_after, Some((0, 3)));
    assert!(series.follow_queue.is_empty());
    assert_eq!(
        evaluate_candidate(&series, EP3, 2000).reason,
        "outside-follow-start"
    );
    assert_eq!(
        evaluate_candidate(&series, EP4, 2000).action,
        JobAction::Add
    );
}

#[test]
fn batch_crossing_the_start_cutoff_is_skipped_whole() {
    let (store, id) = fresh_store();
    let batch = "Quiet Harbor S01E02-E04 1080p";
    seed(
        &store,
        &id,
        &[entry("Quiet Harbor S01E01 1080p", 10), entry(batch, 20)],
    );
    let options = opts(FollowStart::FromEpisode, Some((Some(1), 3)));
    let preview =
        commands::preview_follow(&store, &id, "Quiet Harbor", batch, &options, 1000).unwrap();
    assert_eq!(preview.download_count, 0, "{:?}", preview.rows);
    assert!(preview.rows.iter().all(|r| !r.will_download));
    assert!(preview
        .rows
        .iter()
        .all(|r| r.reason == "outside-follow-start"));
    // The batch had E03 and E04, but E02 crossed the cutoff so nothing of it
    // is queued.
    commands::confirm_follow(&store, &id, "Quiet Harbor", batch, &options, 1000).unwrap();
    let series = store.load_series().unwrap().remove(0);
    assert!(series.follow_queue.is_empty());

    // Later batches entirely on/after the cutoff still download; new singles too.
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E03-E04 1080p", 2000).action,
        JobAction::Add
    );
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E05 1080p", 2000).action,
        JobAction::Add
    );
    // A batch that started before the cutoff stays out even later.
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E02-E05 1080p", 2000).reason,
        "outside-follow-start"
    );
}

#[test]
fn from_episode_requires_a_parsed_episode() {
    let (store, id) = fresh_store();
    seed(&store, &id, &[entry(EP1, 10)]);
    let bad = opts(FollowStart::FromEpisode, None);
    let err = commands::preview_follow(&store, &id, "Quiet Harbor", EP1, &bad, 1000).unwrap_err();
    assert_eq!(err.code, "bad_series");
    let err = commands::confirm_follow(&store, &id, "Quiet Harbor", EP1, &bad, 1000).unwrap_err();
    assert_eq!(err.code, "bad_series");
    assert!(store.load_series().unwrap().is_empty());
}

#[test]
fn waiting_and_better_alternates_are_staged_and_counted() {
    let (store, id) = fresh_store();
    // Keep the show's existing profile (preferred group + wait window).
    let mut series = Series::new(
        &pixeltorrent::store::series_id_for("Quiet Harbor"),
        "Quiet Harbor",
    );
    series.exact = true;
    series.feed_urls = vec![URL.to_owned()];
    series.profile = QualityProfile {
        preferred_groups: vec!["Good".to_owned()],
        wait_hours: 24,
        ..Default::default()
    };
    store.upsert_series(&series).unwrap();

    // Only a non-preferred group: held for the wait window.
    seed(
        &store,
        &id,
        &[entry("[Other] Quiet Harbor - 01 [1080p]", 10)],
    );
    let preview = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        "[Other] Quiet Harbor - 01 [1080p]",
        &opts(FollowStart::AllCached, None),
        1000,
    )
    .unwrap();
    assert_eq!(preview.waiting_count, 1);
    assert_eq!(preview.download_count, 0);
    assert!(preview.rows[0].waiting);
    assert!(!preview.rows[0].will_download);
    assert_eq!(preview.rows[0].reason, "wait-preferred");
    assert!(preview.summary().contains("1 waiting"));

    // Confirm stores the held release in the follow queue too.
    commands::confirm_follow(
        &store,
        &id,
        "Quiet Harbor",
        "[Other] Quiet Harbor - 01 [1080p]",
        &opts(FollowStart::AllCached, None),
        1000,
    )
    .unwrap();
    let saved = store.load_series().unwrap().remove(0);
    assert_eq!(saved.follow_queue.len(), 1);
    assert!(saved.follow_queue[0].title.contains("[Other]"));

    // Preferred and non-preferred for the same episode: the preferred one
    // wins and the alternate is counted as skipped.
    let good = entry("[Good] Quiet Harbor - 02 [1080p]", 30);
    let other = entry("[Other] Quiet Harbor - 02 [1080p]", 20);
    seed(&store, &id, &[good.clone(), other.clone()]);
    let preview = commands::preview_follow(
        &store,
        &id,
        "Quiet Harbor",
        &good.title,
        &opts(FollowStart::AllCached, None),
        1000,
    )
    .unwrap();
    assert_eq!(preview.download_count, 1, "{:?}", preview.rows);
    assert_eq!(preview.skipped_alternates, 1);
    let winner = preview.rows.iter().find(|r| r.will_download).unwrap();
    assert_eq!(winner.title, good.title);
    let loser = preview.rows.iter().find(|r| !r.will_download).unwrap();
    assert_eq!(loser.title, other.title);
}

#[test]
fn season_pack_respects_the_cutoff_and_mixed_numbering_is_reported() {
    let mut series = Series::new("quiet-harbor", "Quiet Harbor");
    series.follow_start = FollowStart::FromEpisode;
    series.follow_from = Some((1, 3));
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01 1080p", 1000).reason,
        "outside-follow-start",
        "same-season pack contains episodes before S01E03"
    );
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S02 1080p", 1000).action,
        JobAction::Add
    );
    series.follow_from = Some((1, 1));
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01 1080p", 1000).action,
        JobAction::Add,
        "starting at S01E01 allows the whole season"
    );

    // An absolute start bound does not silently accept seasonal releases.
    series.follow_from = Some((0, 3));
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S01E04 1080p", 1000).reason,
        "mixed-numbering"
    );
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor S02 1080p", 1000).reason,
        "mixed-numbering"
    );
    // And a seasonal bound does not accept absolute releases.
    series.follow_from = Some((1, 3));
    assert_eq!(
        evaluate_candidate(&series, "Quiet Harbor - 04 [1080p]", 1000).reason,
        "mixed-numbering"
    );
}

#[test]
fn dialog_codec_opens_on_the_release_and_no_preference_clears_it() {
    let (store, id) = fresh_store();
    let release = "[Sub] Quiet Harbor - 01 [1080p][HEVC]";
    seed(&store, &id, &[entry(release, 10)]);
    let codec = following::dialog_codec(&store, "Quiet Harbor", release, None);
    assert_eq!(codec, "HEVC");

    let none = FollowOptions {
        seasons: None,
        codec: Some(String::new()),
        ..opts(FollowStart::AllCached, None)
    };
    commands::confirm_follow(&store, &id, "Quiet Harbor", release, &none, 1000).unwrap();
    let series = store.load_series().unwrap().remove(0);
    assert_eq!(series.profile.preferred_codec, "");
    // Opened again, it shows what was saved rather than the release's codec.
    let codec = following::dialog_codec(&store, "Quiet Harbor", release, None);
    assert_eq!(codec, "");
}
