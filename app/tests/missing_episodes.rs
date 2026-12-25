mod common;
use common::{engine_with, fresh_dir, Fake};
use pixeltorrent::following::ALREADY_OUT;
use pixeltorrent::history::EpisodeRecord;
use pixeltorrent::missing::{
    compute_missing, compute_missing_from_history_entry, compute_missing_with_jobs,
    drop_unneeded_batches, note_request_failure, queue_explicit_download, resume_immediate_error,
    retry_explicit_request, saved_job_action, set_episode_skipped, set_skipped, DialogGuard,
    JobSnap, JobSnapState, MissingResult, MissingStatus, SavedJobAction, SkipReason,
};
use pixeltorrent::rss::NewLink;
use pixeltorrent::series::{
    episode_key, pack_key, record_episode, EpisodeState, ExplicitRequest, ExplicitState,
    FollowStart, JobAction, QualityProfile, Series,
};
use pixeltorrent::series_poll::{
    begin_poll_phase, clear_follow_queue_exact, clear_scanned_backfill, decision_covered_by,
    final_save_ids, plan_explicit_request, plan_for_item, poll_save_series,
    process_explicit_requests, queue_held_back_item, release_covers_waiting, save_poll_shows,
    unowned_action_for, AddedJob, UnownedAction,
};
use pixeltorrent::store::{CachedEntry, EpisodeHistoryEntry, Feed, Store, StoreError};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;

fn feed(url: &str) -> Feed {
    Feed::new(url, "")
}

fn entry(title: &str) -> CachedEntry {
    CachedEntry {
        title: title.to_owned(),
        link: format!("magnet:{title}"),
        time: 1000,
        key: format!("magnet:{title}"),
    }
}

fn caches(feed: &Feed, titles: &[&str]) -> Vec<(String, Vec<CachedEntry>)> {
    vec![(feed.id.clone(), titles.iter().map(|t| entry(t)).collect())]
}

fn downloaded(series: &mut Series, season: Option<u32>, ep: u32, job: &str) {
    series.episodes.insert(
        episode_key(season, ep),
        EpisodeState {
            job_id: job.to_owned(),
            title: format!("Show {} 1080p", episode_key(season, ep)),
            quality_rank: 1,
            resolution: "1080p".to_owned(),
            ..Default::default()
        },
    );
}

fn seasonal1234() -> (Series, Feed) {
    let mut s = Series::new("s1", "Show");
    for ep in [1u32, 2, 4] {
        downloaded(&mut s, Some(1), ep, "job1");
    }
    (s, feed("https://example.com/rss"))
}

fn episodes(result: &MissingResult) -> &[pixeltorrent::missing::MissingEpisode] {
    match result {
        MissingResult::Episodes(list, _) => list,
        other => panic!("expected episodes, got {other:?}"),
    }
}

fn record(keys: &[&str]) -> EpisodeRecord {
    EpisodeRecord {
        series_id: "s1".to_owned(),
        series_title: "Show".to_owned(),
        episode_keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        job_id: "hist-job".to_owned(),
        release_title: "Show 1080p".to_owned(),
        ..Default::default()
    }
}
#[test]
fn flags_gap_between_known_episodes_and_absolute() {
    let (s, f) = seasonal1234();
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(
            &f,
            &[
                "Show S01E01 1080p",
                "Show S01E02 1080p",
                "Show S01E04 1080p",
            ],
        ),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "S01E03");
    assert_eq!(list[0].status, MissingStatus::Unavailable);
    assert_eq!(result.count(), 1);
    let mut abs = Series::new("s1", "Show");
    for ep in [1u32, 2, 4] {
        downloaded(&mut abs, None, ep, "job1");
    }
    let result = compute_missing(&abs, std::slice::from_ref(&f), &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "E03");
    assert_eq!(list[0].season, None);
}

#[test]
fn gaps_do_not_cross_season_boundaries() {
    let mut s = Series::new("s1", "Show");
    for ep in [1u32, 2] {
        downloaded(&mut s, Some(1), ep, "job1");
    }
    for ep in [1u32, 3] {
        downloaded(&mut s, Some(2), ep, "job2");
    }
    let result = compute_missing(&s, &[], &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "S02E02");
}

#[test]
fn batch_and_pack_coverage() {
    let (mut s, f) = seasonal1234();
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &[],
        &[record(&["S01E01", "S01E02"])],
    );
    assert_eq!(episodes(&result)[0].key, "S01E03");
    s.episodes.insert(
        pack_key(1),
        EpisodeState {
            job_id: "pack-job".to_owned(),
            title: "Show S01 1080p".to_owned(),
            ..Default::default()
        },
    );
    let result = compute_missing(&s, std::slice::from_ref(&f), &[], &[]);
    assert!(episodes(&result).is_empty(), "{result:?}");
    let mut sparse = Series::new("s1", "Show");
    downloaded(&mut sparse, Some(1), 4, "job1");
    // A completed history record covers its episodes even without a
    // tracked entry (an uncompleted one would read as Removed, N3).
    let result = compute_missing(
        &sparse,
        std::slice::from_ref(&f),
        &[],
        &[completed_record("hist-job", &["S01E01", "S01E02"])],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "S01E03");
}

#[test]
fn mixed_numbering_is_unsure() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, None, 2, "j2");
    match compute_missing(&s, &[], &[], &[]) {
        MissingResult::Unsure(msg) => assert!(msg.contains("numbering"), "{msg}"),
        other => panic!("expected unsure, got {other:?}"),
    }
}

#[test]
fn gap_over_200_is_unsure() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, None, 1, "j1");
    downloaded(&mut s, None, 300, "j2");
    match compute_missing(&s, &[], &[], &[]) {
        MissingResult::Episodes(list, notes) => {
            assert!(list.is_empty(), "{list:?}");
            assert_eq!(notes.len(), 1);
            assert!(notes[0].contains("200"), "{}", notes[0]);
        }
        other => panic!("expected episodes with note, got {other:?}"),
    }
}

#[test]
fn over_200_gap_makes_only_its_own_season_unsure() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 300, "j300");
    downloaded(&mut s, Some(2), 1, "k1");
    downloaded(&mut s, Some(2), 3, "k3");
    match compute_missing(&s, &[], &[], &[]) {
        MissingResult::Episodes(list, notes) => {
            assert_eq!(list.len(), 1, "{list:?}");
            assert_eq!(list[0].key, "S02E02");
            assert_eq!(notes.len(), 1);
            assert!(notes[0].contains("Season 1"), "{}", notes[0]);
        }
        other => panic!("expected episodes with note, got {other:?}"),
    }
}
#[test]
fn available_best_first_and_rejected() {
    let (s, f) = seasonal1234();
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(
            &f,
            &["Show S01E03 720p", "Show S01E03 1080p", "Show S01E01 1080p"],
        ),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list[0].status, MissingStatus::Available);
    assert_eq!(list[0].releases.len(), 2);
    assert!(list[0].releases[0].title.contains("1080p"), "{list:?}");
    assert!(list[0].releases[1].title.contains("720p"));
    let mut picky = s.clone();
    picky.profile.max_resolution = "720p".to_owned();
    let result = compute_missing(
        &picky,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E03 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list[0].status, MissingStatus::Rejected);
    assert!(
        list[0].explanation.contains("maximum"),
        "{}",
        list[0].explanation
    );
    assert_eq!(result.count(), 1);
}

#[test]
fn only_the_shows_feeds_count() {
    let (s, f) = seasonal1234();
    let other = feed("https://example.com/other");
    let mut s = s;
    s.feed_urls = vec![f.url.clone()];
    let result = compute_missing(
        &s,
        &[f.clone(), other.clone()],
        &caches(&other, &["Show S01E03 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list[0].status, MissingStatus::Unavailable);
    assert!(list[0].releases.is_empty());
}

#[test]
fn skipped_and_before_start_are_distinguishable_and_not_counted() {
    let (mut s, f) = seasonal1234();
    set_skipped(&mut s, "S01E03", true);
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E03 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list[0].status, MissingStatus::Skipped);
    assert_eq!(list[0].skip_reason, Some(SkipReason::UserSkipped));
    assert_eq!(result.count(), 0);
    let (mut s, f) = seasonal1234();
    s.follow_start = FollowStart::FromEpisode;
    s.follow_from = Some((1, 4));
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E03 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list[0].status, MissingStatus::Skipped);
    assert_eq!(list[0].skip_reason, Some(SkipReason::BeforeFollowStart));
    assert_eq!(result.count(), 0);
}

#[test]
fn held_and_already_out_are_not_missing() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 1080p".to_owned(),
            held_title: Some("Show S01E02 1080p".to_owned()),
            held_link: Some("magnet:held".to_owned()),
            ..Default::default()
        },
    );
    let result = compute_missing(&s, &[], &[], &[]);
    // Held episodes are listed as waiting, never counted as missing.
    let rows = episodes(&result);
    assert_eq!(rows.len(), 1, "{result:?}");
    assert_eq!(rows[0].status, MissingStatus::Waiting);
    assert_eq!(result.count(), 0);
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    downloaded(&mut s, Some(1), 2, ALREADY_OUT);
    let result = compute_missing(&s, &[], &[], &[]);
    assert!(episodes(&result).is_empty(), "{result:?}");
}

#[test]
fn unreadable_history_is_reported_not_flagged() {
    let (s, f) = seasonal1234();
    let entry = EpisodeHistoryEntry::Unreadable(StoreError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "broken",
    )));
    let result = compute_missing_from_history_entry(&s, std::slice::from_ref(&f), &[], &entry);
    match result {
        MissingResult::Unreadable(msg) => assert!(!msg.is_empty()),
        other => panic!("expected unreadable, got {other:?}"),
    }
    let result = compute_missing_from_history_entry(
        &s,
        std::slice::from_ref(&f),
        &[],
        &EpisodeHistoryEntry::Missing,
    );
    assert_eq!(episodes(&result)[0].key, "S01E03");
}
fn item(feed_id: &str, title: &str, link: &str) -> NewLink {
    NewLink {
        feed_id: feed_id.to_owned(),
        link: link.to_owned(),
        title: title.to_owned(),
        key: link.to_owned(),
        time: 1000,
    }
}

fn store_with(s: &Series, f: &Feed, titles: &[&str]) -> (std::path::PathBuf, Store) {
    let dir = fresh_dir("missing-store");
    let store = Store::open(&dir).unwrap();
    store.save_feeds(std::slice::from_ref(f)).unwrap();
    store
        .save_entry_cache(&f.id, &titles.iter().map(|t| entry(t)).collect::<Vec<_>>())
        .unwrap();
    store.upsert_series(s).unwrap();
    (dir, store)
}

#[test]
fn skip_survives_restart_blocks_poll_batch_still_downloads_and_undo() {
    let (s, f) = seasonal1234();
    let (dir, store) = store_with(&s, &f, &["Show S01E03 1080p"]);
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    let reopened = Store::open(&dir).unwrap();
    let loaded = reopened.load_series().unwrap();
    assert!(loaded[0].skipped_episodes.contains(&"S01E03".to_owned()));
    let it = item(&f.id, "Show S01E03 1080p", "magnet:e3");
    let plan = plan_for_item(&loaded, std::slice::from_ref(&f), &it, 2000).expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "you-skipped");
    let mut s2 = loaded[0].clone();
    set_skipped(&mut s2, "S01E02", true);
    let batch = item(&f.id, "Show S01E02-E03 1080p", "magnet:batch");
    let plan = plan_for_item(
        std::slice::from_ref(&s2),
        std::slice::from_ref(&f),
        &batch,
        2000,
    )
    .expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    set_episode_skipped(&store, "s1", "S01E03", false, &[]).unwrap();
    let loaded = store.load_series().unwrap();
    assert!(!loaded[0].skipped_episodes.contains(&"S01E03".to_owned()));
    let plan = plan_for_item(&loaded, std::slice::from_ref(&f), &it, 3000).expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
}

fn planned(s: &Series, f: &Feed, title: &str, link: &str) -> pixeltorrent::series_poll::SeriesPlan {
    plan_for_item(
        std::slice::from_ref(s),
        std::slice::from_ref(f),
        &item(&f.id, title, link),
        2000,
    )
    .expect("owned")
}
#[test]
fn explicit_download_before_start_works_and_leaves_boundary_alone() {
    let (mut s, f) = seasonal1234();
    s.follow_start = FollowStart::FromEpisode;
    s.follow_from = Some((1, 4));
    let titles = ["Show S01E03 1080p"];
    let (dir, store) = store_with(&s, &f, &titles);
    let e3 = entry(titles[0]);
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    assert!(!queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let reopened = Store::open(&dir).unwrap();
    let loaded = reopened.load_series().unwrap();
    assert_eq!(loaded[0].explicit_requests.len(), 1);
    assert_eq!(loaded[0].explicit_requests[0].episode_key, "S01E03");
    assert_eq!(loaded[0].explicit_requests[0].state, ExplicitState::Queued);
    assert!(loaded[0].follow_queue.is_empty());
    assert_eq!(loaded[0].follow_start, FollowStart::FromEpisode);
    assert_eq!(loaded[0].follow_from, Some((1, 4)));
    // While the request waits, the list shows it as queued.
    let next = compute_missing(
        &loaded[0],
        std::slice::from_ref(&f),
        &caches(&f, &titles),
        &[],
    );
    let list = episodes(&next);
    assert_eq!(list.len(), 1);
    assert!(list[0].queued_request);
    assert_eq!(list[0].status, MissingStatus::Skipped);
    assert_eq!(list[0].skip_reason, Some(SkipReason::BeforeFollowStart));
    let decision =
        plan_explicit_request(&loaded[0], &loaded[0].explicit_requests[0], 3000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert!(decision.keys.contains(&"S01E03".to_owned()));
    assert_eq!(loaded[0].follow_from, Some((1, 4)));
}

#[test]
fn explicit_download_passes_skip_and_wait_hold_for_that_release_only() {
    let (mut s, f) = seasonal1234();
    s.profile.wait_hours = 24;
    s.profile.preferred_groups = vec!["Good".to_owned()];
    set_skipped(&mut s, "S01E03", true);
    let titles = ["[Okay] Show S01E03 1080p"];
    let (_dir, store) = store_with(&s, &f, &titles);
    let e3 = entry(titles[0]);
    let normal = planned(&s, &f, titles[0], &e3.link);
    assert_eq!(normal.decision.action, JobAction::Ignore);
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let loaded = store.load_series().unwrap();
    assert!(loaded[0].skipped_episodes.contains(&"S01E03".to_owned()));
    let decision =
        plan_explicit_request(&loaded[0], &loaded[0].explicit_requests[0], 3000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.reason, "explicit-download");
    let other = planned(&loaded[0], &f, "[Okay] Show S01E03 720p", "magnet:other");
    assert_eq!(other.decision.action, JobAction::Ignore);
    assert_eq!(other.decision.reason, "you-skipped");
}
#[test]
fn explicit_request_uses_stored_link_even_when_feed_is_gone() {
    let (mut s, _f) = seasonal1234();
    let req = ExplicitRequest {
        episode_key: "S01E03".to_owned(),
        feed_id: "gone-feed".to_owned(),
        title: "Show S01E03 1080p".to_owned(),
        link: "magnet:gone".to_owned(),
        time: 1,
        attempts: 0,
        failed_job_id: String::new(),
        state: ExplicitState::Queued,
        for_others: false,
    };
    s.explicit_requests.push(req.clone());
    let decision = plan_explicit_request(&s, &req, 3000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert!(decision.keys.contains(&"S01E03".to_owned()));
}

#[test]
fn skip_and_request_made_during_fetch_survive_the_poll() {
    // Disk changes during the fetch (user skip + queued request) are the
    // fresh copy the locked phase decides on; intake changes persist too.
    let (base, f) = seasonal1234();
    let (_dir, store) = store_with(&base, &f, &[]);
    let snapshot = vec![base.clone()];
    let series_list = vec![base.clone()];
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    let e3 = entry("Show S01E03 1080p");
    store
        .save_entry_cache(&f.id, std::slice::from_ref(&e3))
        .unwrap();
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let (mut working, early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
    assert!(early.is_empty());
    assert!(working[0].skipped_episodes.contains(&"S01E03".to_owned()));
    assert_eq!(working[0].explicit_requests.len(), 1);
    downloaded(&mut working[0], Some(1), 5, "poll-job");
    let problems = save_poll_shows(&store, &working, &[0]);
    assert!(problems.is_empty(), "{problems:?}");
    let reloaded = store.load_series().unwrap();
    assert!(reloaded[0].skipped_episodes.contains(&"S01E03".to_owned()));
    assert_eq!(reloaded[0].explicit_requests.len(), 1);
    assert!(reloaded[0].episodes.contains_key("S01E05"));
}

fn fake_adder<'a>(
    fake: &'a RefCell<FakeAdd>,
) -> impl FnMut(&Series, &ExplicitRequest, Option<&[u8]>) -> Result<AddedJob, String> + 'a {
    move |_s: &Series, r: &ExplicitRequest, _b: Option<&[u8]>| -> Result<AddedJob, String> {
        let mut f = fake.borrow_mut();
        f.calls.push(r.link.clone());
        if let Some(e) = f.errors.get(&r.link) {
            return Err(e.clone());
        }
        Ok(AddedJob {
            job_id: if r.failed_job_id.is_empty() {
                format!("job-{}", r.link)
            } else {
                r.failed_job_id.clone()
            },
            immediate_error: f.immediate.get(&r.link).cloned(),
        })
    }
}

/// One poll's locked phase through the same lib functions as the worker:
/// begin (fresh load + failed early saves), request phase, save.
#[allow(clippy::too_many_arguments)]
fn run_locked_phase(
    store: &Store,
    snapshot: &[Series],
    series_list: &[Series],
    failed_early: &[String],
    prefetched: &HashMap<String, Vec<u8>>,
    fetch_failed: &HashMap<String, bool>,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    fake: &RefCell<FakeAdd>,
) -> Result<(Vec<Series>, pixeltorrent::series_poll::ExplicitPhaseOutcome), String> {
    let (mut working, early_changed) =
        begin_poll_phase(store, snapshot, series_list, failed_early).map_err(|e| e.to_string())?;
    let mut add = fake_adder(fake);
    let mut idx = drop_unneeded_batches(store, &mut working, jobs);
    let outcome = process_explicit_requests(
        &mut working,
        prefetched,
        fetch_failed,
        records,
        jobs,
        2000,
        &mut add,
    );
    idx.extend(outcome.dirty.iter().copied());
    idx.extend(early_changed.iter().copied());
    idx.sort_unstable();
    idx.dedup();
    let problems = save_poll_shows(store, &working, &idx);
    assert!(problems.is_empty(), "{problems:?}");
    Ok((working, outcome))
}

#[test]
fn request_and_preset_change_during_one_poll_both_kept() {
    let (base, _f) = seasonal1234();
    let mut working = base.clone();
    downloaded(&mut working, Some(1), 5, "poll-job");
    let mut stored = base.clone();
    stored.profile.max_resolution = "720p".to_owned();
    stored.preset_id = Some("preset-1".to_owned());
    set_skipped(&mut stored, "S01E03", true);
    stored
        .explicit_requests
        .push(req("S01E04", "feed1", "Show S01E04 1080p", "magnet:e4"));
    working.explicit_requests = stored.explicit_requests.clone();
    let merged = poll_save_series(&base, Some(&stored), &working).expect("merged");
    assert_eq!(merged.profile.max_resolution, "720p");
    assert_eq!(merged.preset_id.as_deref(), Some("preset-1"));
    assert!(merged.skipped_episodes.contains(&"S01E03".to_owned()));
    assert_eq!(merged.explicit_requests.len(), 1);
    assert!(merged.episodes.contains_key("S01E05"));
}

#[test]
fn early_save_failure_still_saves_request_and_queue_changes() {
    let (mut s, f) = seasonal1234();
    s.follow_queue.push(pixeltorrent::series::PendingRelease {
        feed_id: f.id.clone(),
        title: "Show S01E03 1080p".to_owned(),
        link: "magnet:e3".to_owned(),
        key: "magnet:e3".to_owned(),
        time: 1000,
    });
    s.explicit_requests
        .push(req("S01E03", &f.id, "Show S01E03 720p", "magnet:720"));
    let (_dir, store) = store_with(&s, &f, &[]);
    // Baseline after the early saves: the queue prune's save failed, so
    // disk (and the snapshot) still carry the queue entry.
    let snapshot = store.load_series().unwrap();
    // The poll copy has the prune applied.
    let mut series_list = snapshot.clone();
    series_list[0].follow_queue.clear();
    let save_ids = final_save_ids(&["s1".to_string()], &["s1".to_string()], true);
    assert_eq!(save_ids, vec!["s1".to_string()]);
    // Locked phase: fresh load, failed early save reapplied, request
    // processed, everything saved.
    let fake = RefCell::new(FakeAdd::default());
    let (_working, outcome) = run_locked_phase(
        &store,
        &snapshot,
        &series_list,
        &["s1".to_string()],
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(outcome.added.len(), 1);
    let reloaded = store.load_series().unwrap();
    assert!(reloaded[0].follow_queue.is_empty());
    assert!(reloaded[0].explicit_requests.is_empty());
    assert!(reloaded[0].episodes.contains_key("S01E03"));
}

#[test]
fn preset_apply_repair_delete_keep_skips_and_requests() {
    let (s, f) = seasonal1234();
    let titles = ["Show S01E03 1080p"];
    let (_dir, store) = store_with(&s, &f, &titles);
    let e3 = entry(titles[0]);
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    set_episode_skipped(&store, "s1", "S01E04", true, &[]).unwrap();
    let profile = QualityProfile {
        max_resolution: "720p".to_owned(),
        ..Default::default()
    };
    let preset = pixeltorrent::quality_presets::create_preset(&store, "Combo", &profile).unwrap();
    pixeltorrent::quality_presets::apply_preset_shows(
        &store,
        &preset.id,
        &[("s1".to_string(), true)],
    )
    .unwrap();
    let loaded = store.load_series().unwrap();
    assert_eq!(loaded[0].preset_id.as_deref(), Some(preset.id.as_str()));
    assert_eq!(loaded[0].profile.max_resolution, "720p");
    assert!(loaded[0].skipped_episodes.contains(&"S01E04".to_owned()));
    assert_eq!(loaded[0].explicit_requests.len(), 1);
    pixeltorrent::quality_presets::repair_presets(&store).unwrap();
    let loaded = store.load_series().unwrap();
    assert!(loaded[0].skipped_episodes.contains(&"S01E04".to_owned()));
    assert_eq!(loaded[0].explicit_requests.len(), 1);
    pixeltorrent::quality_presets::delete_preset(&store, &preset.id).unwrap();
    let loaded = store.load_series().unwrap();
    assert_eq!(loaded[0].preset_id, None);
    assert!(loaded[0].skipped_episodes.contains(&"S01E04".to_owned()));
    assert_eq!(loaded[0].explicit_requests.len(), 1);
}

#[test]
fn old_series_json_without_missing_fields_still_loads() {
    let s: Series = serde_json::from_str(r#"{"id":"s1","title":"Show"}"#).unwrap();
    assert!(s.skipped_episodes.is_empty());
    assert!(s.explicit_requests.is_empty());
    let p: pixeltorrent::series::PendingRelease =
        serde_json::from_str(r#"{"feed_id":"f","title":"t","link":"l","key":"k"}"#).unwrap();
    assert_eq!(p.time, 0);
    let r: ExplicitRequest =
        serde_json::from_str(r#"{"episode_key":"S01E03","feed_id":"f","link":"l","title":"t"}"#)
            .unwrap();
    assert_eq!(r.state, ExplicitState::Queued);
    assert_eq!(r.attempts, 0);
}

fn req(episode_key: &str, feed_id: &str, title: &str, link: &str) -> ExplicitRequest {
    ExplicitRequest {
        episode_key: episode_key.to_owned(),
        feed_id: feed_id.to_owned(),
        title: title.to_owned(),
        link: link.to_owned(),
        time: 1000,
        attempts: 0,
        failed_job_id: String::new(),
        state: ExplicitState::Queued,
        for_others: false,
    }
}

#[derive(Default)]
struct FakeAdd {
    calls: Vec<String>,
    errors: HashMap<String, String>,
    immediate: HashMap<String, String>,
}

fn run_phase(
    shows: &mut [Series],
    prefetched: &HashMap<String, Vec<u8>>,
    fetch_failed: &HashMap<String, bool>,
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
    fake: &RefCell<FakeAdd>,
) -> pixeltorrent::series_poll::ExplicitPhaseOutcome {
    let mut add =
        |_s: &Series, r: &ExplicitRequest, _b: Option<&[u8]>| -> Result<AddedJob, String> {
            let mut f = fake.borrow_mut();
            f.calls.push(r.link.clone());
            if let Some(e) = f.errors.get(&r.link) {
                return Err(e.clone());
            }
            Ok(AddedJob {
                job_id: if r.failed_job_id.is_empty() {
                    format!("job-{}", r.link)
                } else {
                    r.failed_job_id.clone()
                },
                immediate_error: f.immediate.get(&r.link).cloned(),
            })
        };
    process_explicit_requests(
        shows,
        prefetched,
        fetch_failed,
        records,
        jobs,
        2000,
        &mut add,
    )
}

#[test]
fn chosen_720p_wins_over_eligible_1080p_in_same_poll() {
    let (mut s, f) = seasonal1234();
    s.explicit_requests
        .push(req("S01E03", &f.id, "Show S01E03 720p", "magnet:720"));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1);
    assert_eq!(outcome.added[0].job_id, "job-magnet:720");
    assert!(shows[0].explicit_requests.is_empty());
    assert!(shows[0].episodes["S01E03"].explicit_choice);
    // Same poll and next poll: the better automatic release must not
    // replace the user's choice.
    let auto = item(&f.id, "Show S01E03 1080p", "magnet:1080");
    for now in [3000, 9000] {
        let plan = plan_for_item(&shows, std::slice::from_ref(&f), &auto, now).expect("owned");
        assert_eq!(plan.decision.action, JobAction::Ignore, "now={now}");
        assert_eq!(plan.decision.reason, "explicit-choice", "now={now}");
    }
    let st = &shows[0].episodes["S01E03"];
    assert_eq!(st.job_id, "job-magnet:720");
    assert!(st.title.contains("720p"), "{}", st.title);
}

#[test]
fn batch_upgrade_over_chosen_episode_keeps_choice_now_and_later() {
    let (mut s, f) = seasonal1234();
    s.explicit_requests
        .push(req("S01E03", &f.id, "Show S01E03 720p", "magnet:720"));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1);
    // A later batch covering the chosen episode plus a new one adds only
    // the new episode; the chosen entry keeps its job and upgrade flag.
    let batch = item(&f.id, "Show S01E03-E05 1080p", "magnet:batch");
    let plan = plan_for_item(&shows, std::slice::from_ref(&f), &batch, 9000).expect("owned");
    assert_eq!(plan.decision.action, JobAction::Add);
    assert_eq!(plan.decision.keys, vec!["S01E05".to_owned()]);
    let st = &shows[0].episodes["S01E03"];
    assert_eq!(st.job_id, "job-magnet:720");
    assert!(!st.upgraded);
}

#[test]
fn explicit_batch_leaves_downloaded_episode_and_upgrade_flag_alone() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "job1");
    downloaded(&mut s, Some(1), 2, "job2");
    downloaded(&mut s, Some(1), 4, "job4");
    s.episodes.get_mut("S01E02").unwrap().upgraded = true;
    let chosen = req("S01E03", "feed1", "Show S01E02-E03 1080p", "magnet:batch");
    let decision = plan_explicit_request(&s, &chosen, 2000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, vec!["S01E03".to_owned()]);
    record_episode(
        &mut s,
        &decision,
        "jobbatch",
        &chosen.title,
        &chosen.link,
        2000,
    );
    let e2 = &s.episodes["S01E02"];
    assert_eq!(e2.job_id, "job2");
    assert!(e2.upgraded);
    assert_eq!(s.episodes["S01E03"].job_id, "jobbatch");
}

#[test]
fn season_pack_accepted_when_chosen_for_missing_episode() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "job1");
    downloaded(&mut s, Some(1), 3, "job3");
    let (s_f, f) = (s.clone(), feed("https://example.com/rss"));
    let pack_title = "[Group] Show S01 Complete (1080p)";
    let result = compute_missing(
        &s_f,
        std::slice::from_ref(&f),
        &caches(&f, &[pack_title]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "S01E02");
    assert_eq!(list[0].status, MissingStatus::Available);
    assert!(list[0]
        .releases
        .iter()
        .any(|r| r.title.contains("Complete")));
    let chosen = req("S01E02", &f.id, pack_title, "magnet:pack");
    let decision = plan_explicit_request(&s, &chosen, 2000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, vec!["S01PACK".to_owned()]);
}

#[test]
fn held_episode_is_waiting_with_download_choice_and_explicit_replaces_hold() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "job1");
    downloaded(&mut s, Some(1), 3, "job3");
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 720p".to_owned(),
            held_title: Some("Show S01E02 720p".to_owned()),
            held_link: Some("magnet:held720".to_owned()),
            pending_upgrade_until: Some(99999),
            ..Default::default()
        },
    );
    let f = feed("https://example.com/rss");
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E02 720p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].key, "S01E02");
    assert_eq!(list[0].status, MissingStatus::Waiting);
    assert!(
        list[0].explanation.contains("Waiting"),
        "{}",
        list[0].explanation
    );
    assert_eq!(result.count(), 0);
    assert!(list[0].releases.iter().any(|r| r.title.contains("720p")));
    let chosen = req(
        "S01E02",
        &f.id,
        "Show S01E02 720p",
        "magnet:Show S01E02 720p",
    );
    let decision = plan_explicit_request(&s, &chosen, 2000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, vec!["S01E02".to_owned()]);
    record_episode(&mut s, &decision, "jobx", &chosen.title, &chosen.link, 2000);
    let st = &s.episodes["S01E02"];
    assert_eq!(st.job_id, "jobx");
    assert!(st.held_title.is_none());
}

#[test]
fn skip_and_request_arriving_before_decision_are_honoured() {
    let (base, f) = seasonal1234();
    let auto = item(&f.id, "Show S01E03 1080p", "magnet:e3");
    // Stale poll snapshot would download it...
    let stale = plan_for_item(
        std::slice::from_ref(&base),
        std::slice::from_ref(&f),
        &auto,
        2000,
    )
    .expect("owned");
    assert_eq!(stale.decision.action, JobAction::Add);
    // ...but the freshest stored copy (re-read before deciding) has a skip
    // and an explicit request made while torrent bytes were fetched.
    let mut fresh = base.clone();
    set_skipped(&mut fresh, "S01E03", true);
    fresh
        .explicit_requests
        .push(req("S01E03", &f.id, "Show S01E03 720p", "magnet:720"));
    let plan =
        plan_for_item(&[fresh.clone()], std::slice::from_ref(&f), &auto, 2000).expect("owned");
    assert_eq!(plan.decision.action, JobAction::Ignore);
    assert_eq!(plan.decision.reason, "you-skipped");
    let decision = plan_explicit_request(&fresh, &fresh.explicit_requests[0], 2000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
}

#[test]
fn paused_show_explicit_request_still_plans_add() {
    let (mut s, f) = seasonal1234();
    s.monitored = false;
    let titles = ["Show S01E03 1080p"];
    let (_dir, store) = store_with(&s, &f, &titles);
    let e3 = entry(titles[0]);
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let loaded = store.load_series().unwrap();
    assert!(!loaded[0].monitored);
    // Automatic intake stays off for an unmonitored show...
    let auto = item(&f.id, "Show S01E03 1080p", "magnet:e3");
    assert!(plan_for_item(&loaded, std::slice::from_ref(&f), &auto, 2000).is_none());
    // ...but the explicit choice is still processed.
    let decision =
        plan_explicit_request(&loaded[0], &loaded[0].explicit_requests[0], 3000, &[], &[]);
    assert_eq!(decision.action, JobAction::Add);
}

#[test]
fn temporary_failures_retry_three_polls_then_fail_and_try_again() {
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    note_request_failure(&mut r, false, "network down".to_owned(), None);
    assert_eq!(r.state, ExplicitState::Queued);
    assert_eq!(r.attempts, 1);
    note_request_failure(&mut r, false, "network down".to_owned(), None);
    assert_eq!(r.state, ExplicitState::Queued);
    assert_eq!(r.attempts, 2);
    note_request_failure(&mut r, false, "network down".to_owned(), None);
    assert_eq!(r.state, ExplicitState::Failed("network down".to_owned()));
    let mut permanent = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    note_request_failure(&mut permanent, true, "invalid torrent".to_owned(), None);
    assert_eq!(
        permanent.state,
        ExplicitState::Failed("invalid torrent".to_owned())
    );
    assert_eq!(permanent.attempts, 1);

    // The list shows the failure, keep the other releases, Try again requeues.
    let (s0, f) = seasonal1234();
    let titles = ["Show S01E03 1080p"];
    let (_dir, store) = store_with(&s0, &f, &titles);
    let e3 = entry(titles[0]);
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let mut loaded = store.load_series().unwrap();
    note_request_failure(
        &mut loaded[0].explicit_requests[0],
        true,
        "Could not add this release: invalid torrent".to_owned(),
        None,
    );
    store.upsert_series(&loaded[0]).unwrap();
    let result = compute_missing(
        &loaded[0],
        std::slice::from_ref(&f),
        &caches(&f, &titles),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, MissingStatus::Available);
    let failed_reason = list[0].failed_request.clone().expect("failed reason shown");
    assert!(failed_reason.contains("invalid torrent"), "{failed_reason}");
    assert!(!list[0].releases.is_empty());
    assert!(retry_explicit_request(&store, "s1", "S01E03").unwrap());
    assert!(!retry_explicit_request(&store, "s1", "S01E03").unwrap());
    let loaded = store.load_series().unwrap();
    assert_eq!(loaded[0].explicit_requests[0].state, ExplicitState::Queued);
    assert_eq!(loaded[0].explicit_requests[0].attempts, 0);
    let result = compute_missing(
        &loaded[0],
        std::slice::from_ref(&f),
        &caches(&f, &titles),
        &[],
    );
    let list = episodes(&result);
    assert!(list[0].queued_request);
    assert!(list[0].failed_request.is_none());
}

fn series_with_failed_e3(job: &str, title: &str) -> Series {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "job1");
    downloaded(&mut s, Some(1), 2, "job1");
    downloaded(&mut s, Some(1), 4, "job1");
    s.episodes.insert(
        "S01E03".to_owned(),
        EpisodeState {
            job_id: job.to_owned(),
            title: title.to_owned(),
            link: "magnet:e3".to_owned(),
            ..Default::default()
        },
    );
    s
}

fn completed_record(job: &str, keys: &[&str]) -> EpisodeRecord {
    let mut r = record(keys);
    r.job_id = job.to_owned();
    r.completed_at = Some(500);
    r
}

#[test]
fn job_in_error_without_completion_is_failed_row_and_late_success_clears_it() {
    let s = series_with_failed_e3("magnetjob", "Show S01E03 1080p");
    let failed = vec![JobSnap {
        id: "magnetjob".to_owned(),
        state: JobSnapState::Error,
        error: Some("metadata fetch failed: timeout".to_owned()),
    }];
    let result = compute_missing_with_jobs(&s, &[], &[], &[], &failed);
    let rows = episodes(&result);
    assert_eq!(rows.len(), 1, "{result:?}");
    assert_eq!(rows[0].key, "S01E03");
    assert_eq!(rows[0].status, MissingStatus::Failed);
    assert!(
        rows[0].explanation.contains("Download failed"),
        "{}",
        rows[0].explanation
    );
    assert!(
        rows[0].explanation.contains("timeout"),
        "{}",
        rows[0].explanation
    );
    assert_eq!(rows[0].failed_job.as_deref(), Some("magnetjob"));
    assert!(
        rows[0].failed_title.contains("1080p"),
        "{}",
        rows[0].failed_title
    );
    assert_eq!(result.count(), 0);
    assert_eq!(result.failed_count(), 1);
    // Nothing was deleted: the recorded entry is untouched.
    assert!(s.episodes.contains_key("S01E03"));
    // The magnet later succeeds: the row disappears by itself.
    let result = compute_missing_with_jobs(&s, &[], &[], &[], &[]);
    assert!(episodes(&result).is_empty(), "{result:?}");
}

#[test]
fn completed_episode_stays_downloaded_after_failed_upgrade() {
    let s = series_with_failed_e3("jobB", "Show S01E03 2160p");
    let records = vec![completed_record("jobA", &["S01E03"])];
    let failed = vec![JobSnap {
        id: "jobB".to_owned(),
        state: JobSnapState::Error,
        error: Some("boom".to_owned()),
    }];
    let result = compute_missing_with_jobs(&s, &[], &[], &records, &failed);
    // Any completed record wins: the episode is downloaded, whatever a
    // later attempt did. It is never listed as missing or failed.
    assert!(episodes(&result).is_empty(), "{result:?}");
    assert_eq!(result.count(), 0);
    assert_eq!(result.failed_count(), 0);
}

#[test]
fn completed_episode_stays_downloaded_after_removed_upgrade() {
    let s = series_with_failed_e3("jobB", "Show S01E03 2160p");
    let mut upgrade_rec = record(&["S01E03"]);
    upgrade_rec.job_id = "jobB".to_owned();
    upgrade_rec.removed_incomplete = true;
    let records = vec![completed_record("jobA", &["S01E03"]), upgrade_rec];
    let result = compute_missing_with_jobs(&s, &[], &[], &records, &[]);
    assert!(episodes(&result).is_empty(), "{result:?}");
}

#[test]
fn old_seeded_show_with_removed_torrents_has_nothing_missing() {
    // History seeded from older shows has no completion time and the
    // torrents were removed long ago: that is not proof of unfinished.
    let mut s = Series::new("s1", "Show");
    for ep in [1u32, 2, 3, 4] {
        downloaded(&mut s, Some(1), ep, "oldjob");
    }
    let mut rec = record(&["S01E01", "S01E02", "S01E03", "S01E04"]);
    rec.job_id = "oldjob".to_owned();
    let result = compute_missing(&s, &[], &[], &[rec]);
    assert!(episodes(&result).is_empty(), "{result:?}");
    assert_eq!(result.count(), 0);
}

#[test]
fn removing_unfinished_torrent_marks_history_and_lists_removed() {
    use pixeltorrent::engine::{Engine, EngineCaps};
    use pixeltorrent::peersession::{PeerSession, Source};
    let dir = fresh_dir("remove-mark");
    let store = Store::open(&dir).unwrap();
    let backend = PeerSession::new_ephemeral(dir.join("data")).unwrap();
    let mut bytes =
        b"d8:announce8:http://x4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:"
            .to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    for id in ["bb", "cc"] {
        backend.remember_source(
            id,
            Source::TorrentBytes {
                bytes: bytes.clone(),
            },
        );
    }
    let mut engine = Engine::new(
        backend,
        store.clone(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    engine
        .add("cc".into(), "y".to_owned(), String::new())
        .unwrap();
    // History: bb never completed, cc completed long ago.
    store
        .transact_episode_history(|h| {
            let mut rec_bb = record(&["S01E03"]);
            rec_bb.job_id = "bb".to_owned();
            rec_bb.completed_at = None;
            h.records.push(rec_bb);
            h.records.push(completed_record("cc", &["S01E04"]));
            true
        })
        .unwrap();
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "other");
    downloaded(&mut s, Some(1), 2, "other");
    downloaded(&mut s, Some(1), 3, "bb");
    downloaded(&mut s, Some(1), 4, "cc");
    store.upsert_series(&s).unwrap();
    let report = pixeltorrent::commands::remove_jobs_with_history(
        &mut engine,
        &store,
        &["bb".to_string(), "cc".to_string()],
        false,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let loaded = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        _ => panic!("history should load"),
    };
    let bb = loaded
        .records
        .iter()
        .find(|r| r.job_id == "bb")
        .expect("bb record");
    assert!(bb.removed_incomplete);
    let cc = loaded
        .records
        .iter()
        .find(|r| r.job_id == "cc")
        .expect("cc record");
    assert!(!cc.removed_incomplete);
    // The unfinished episode now lists as Removed; the finished one does not.
    let result = compute_missing_with_jobs(&s, &[], &[], &loaded.records, &[]);
    let rows = episodes(&result);
    assert_eq!(rows.len(), 1, "{result:?}");
    assert_eq!(rows[0].key, "S01E03");
    assert_eq!(rows[0].status, MissingStatus::Removed);
}

#[test]
fn completed_job_in_error_snapshot_is_not_failed() {
    // Metadata failure reported for a torrent that had already completed:
    // the completed record stands, no failure row.
    let s = series_with_failed_e3("jobA", "Show S01E03 1080p");
    let records = vec![completed_record("jobA", &["S01E03"])];
    let failed = vec![JobSnap {
        id: "jobA".to_owned(),
        state: JobSnapState::Error,
        error: Some("late metadata error".to_owned()),
    }];
    let result = compute_missing_with_jobs(&s, &[], &[], &records, &failed);
    assert!(episodes(&result).is_empty(), "{result:?}");
    assert_eq!(result.failed_count(), 0);
}

#[test]
fn two_shows_same_episode_number_requests_are_independent() {
    let mut a = Series::new("sa", "ShowA");
    let mut b = Series::new("sb", "ShowB");
    for ep in [1u32, 2, 4] {
        downloaded(&mut a, Some(1), ep, "ja");
        downloaded(&mut b, Some(1), ep, "jb");
    }
    a.explicit_requests
        .push(req("S01E03", "fa", "ShowA S01E03 1080p", "magnet:a3"));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![a, b];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1);
    assert_eq!(outcome.added[0].series_index, 0);
    assert_eq!(fake.borrow().calls, vec!["magnet:a3".to_owned()]);
    assert!(shows[0].episodes.contains_key("S01E03"));
    assert!(!shows[1].episodes.contains_key("S01E03"));
    assert!(shows[1].explicit_requests.is_empty());
    // The covered-set helper is scoped per show: B's same episode number
    // is not covered by A's delivery.
    let covered: HashSet<(String, String)> =
        HashSet::from([("sa".to_owned(), "S01E03".to_owned())]);
    let decision = pixeltorrent::series::evaluate_candidate(&shows[1], "ShowB S01E03 1080p", 3000);
    assert!(!decision_covered_by(&decision, "sb", &covered));
    assert!(decision_covered_by(&decision, "sa", &covered));
}

#[test]
fn deferred_torrent_file_holds_back_automatic_release() {
    let (mut s, f) = seasonal1234();
    s.explicit_requests.push(req(
        "S01E03",
        &f.id,
        "Show S01E03 720p",
        "https://x/e3.torrent",
    ));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty());
    assert!(outcome.failed.is_empty());
    assert_eq!(outcome.deferred.len(), 1);
    assert!(fake.borrow().calls.is_empty());
    // Untouched: still queued, no attempt burned.
    assert_eq!(shows[0].explicit_requests.len(), 1);
    assert_eq!(shows[0].explicit_requests[0].attempts, 0);
    assert_eq!(shows[0].explicit_requests[0].state, ExplicitState::Queued);
    // The worker holds back automatic releases of the deferred episode.
    let deferred: HashSet<(String, String)> = outcome.deferred.iter().cloned().collect();
    let auto = item(&f.id, "Show S01E03 1080p", "magnet:auto");
    let plan = plan_for_item(&shows, std::slice::from_ref(&f), &auto, 3000).expect("owned");
    assert!(decision_covered_by(&plan.decision, "s1", &deferred));
}

#[test]
fn held_episode_inside_batch_is_always_recorded() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "job1");
    downloaded(&mut s, Some(1), 4, "job4");
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 720p".to_owned(),
            held_title: Some("Show S01E02 720p".to_owned()),
            held_link: Some("magnet:held".to_owned()),
            pending_upgrade_until: Some(99999),
            ..Default::default()
        },
    );
    s.explicit_requests.push(req(
        "S01E02",
        "feed1",
        "Show S01E02-E03 1080p",
        "magnet:batch",
    ));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    let keys = &outcome.added[0].decision.keys;
    assert!(keys.contains(&"S01E02".to_owned()), "{keys:?}");
    assert!(keys.contains(&"S01E03".to_owned()), "{keys:?}");
    assert_eq!(shows[0].episodes["S01E02"].job_id, "job-magnet:batch");
    assert_eq!(shows[0].episodes["S01E03"].job_id, "job-magnet:batch");
}

#[test]
fn pack_of_two_seasons_lifts_only_requested_season() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    downloaded(&mut s, Some(2), 1, "k1");
    downloaded(&mut s, Some(2), 2, "k2");
    let f = feed("https://example.com/rss");
    let pack_title = "[Group] Show S01 Complete S02 Complete (1080p)";
    // The list warns that season 2 is already had, before the user picks.
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &[pack_title]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1, "{result:?}");
    assert_eq!(list[0].key, "S01E02");
    let rel = list[0]
        .releases
        .iter()
        .find(|r| r.title.contains("Complete"))
        .expect("pack offered");
    assert!(rel.note.contains("which you already have"), "{}", rel.note);
    assert!(
        rel.note.contains("whole pack will be downloaded"),
        "{}",
        rel.note
    );
    // Choosing it records only the requested season's pack.
    s.explicit_requests
        .push(req("S01E02", &f.id, pack_title, "magnet:pack2"));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].decision.keys, vec!["S01PACK".to_owned()]);
    assert!(shows[0].episodes.contains_key("S01PACK"));
    assert!(!shows[0].episodes.contains_key("S02PACK"));
    assert_eq!(shows[0].episodes["S02E01"].job_id, "k1");
}

#[test]
fn saved_absolute_number_downloads_as_saved() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 12, "j12");
    s.last_episode = Some((Some(1), 12));
    // Saved as absolute E13: evaluated with the saved numbering (no season
    // hint), it downloads as E13 even though the show moved to S01E12.
    s.explicit_requests
        .push(req("E13", "feed1", "[G] Show - 13 1080p", "magnet:13"));
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert!(outcome.added[0].decision.keys.contains(&"E13".to_owned()));
    assert!(shows[0].episodes.contains_key("E13"));
    assert!(!shows[0].episodes.contains_key("S01E13"));
}

#[test]
fn request_satisfied_by_another_download_is_dropped_without_adding() {
    let (mut s, _f) = seasonal1234();
    s.explicit_requests
        .push(req("S01E03", "feed1", "Show S01E03 720p", "magnet:720"));
    // Another path downloaded the episode before the poll ran.
    downloaded(&mut s, Some(1), 3, "other-job");
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty());
    assert!(outcome.failed.is_empty());
    assert!(fake.borrow().calls.is_empty());
    assert!(shows[0].explicit_requests.is_empty());
    assert_eq!(shows[0].episodes["S01E03"].job_id, "other-job");
}

#[test]
fn job_immediately_in_error_is_failure_not_success() {
    let (mut s, _f) = seasonal1234();
    s.explicit_requests
        .push(req("S01E03", "feed1", "Show S01E03 1080p", "magnet:dead"));
    let mut fake = FakeAdd::default();
    fake.immediate.insert(
        "magnet:dead".to_owned(),
        "metadata fetch failed: timeout".to_owned(),
    );
    let fake = RefCell::new(fake);
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty(), "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1);
    assert!(
        outcome.failed[0].reason_text.contains("metadata"),
        "{}",
        outcome.failed[0].reason_text
    );
    // Nothing recorded, request kept as failed for the list.
    assert!(!shows[0].episodes.contains_key("S01E03"));
    assert!(matches!(
        shows[0].explicit_requests[0].state,
        ExplicitState::Failed(_)
    ));
}

#[test]
fn already_present_error_job_is_failure_not_success() {
    let (mut s, _f) = seasonal1234();
    s.explicit_requests.push(req(
        "S01E03",
        "feed1",
        "Show S01E03 1080p",
        "magnet:present",
    ));
    let mut fake = FakeAdd::default();
    fake.immediate.insert(
        "magnet:present".to_owned(),
        "already in queue with error: torrent not found".to_owned(),
    );
    let fake = RefCell::new(fake);
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty(), "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1);
    assert!(!shows[0].episodes.contains_key("S01E03"));
}

#[test]
fn held_episode_without_cache_still_offers_held_link() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 720p".to_owned(),
            held_title: Some("Show S01E02 720p".to_owned()),
            held_link: Some("magnet:held720".to_owned()),
            pending_upgrade_until: Some(99999),
            ..Default::default()
        },
    );
    let result = compute_missing(&s, &[], &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, MissingStatus::Waiting);
    assert_eq!(list[0].releases.len(), 1);
    assert_eq!(list[0].releases[0].link, "magnet:held720");
    assert!(list[0].releases[0].title.contains("720p"));
    // Queueing from the held link stores a request for the next poll.
    let f = feed("https://example.com/rss");
    let (_dir, store) = store_with(&s, &f, &[]);
    assert!(queue_explicit_download(&store, "s1", "", "magnet:held720", "S01E02", &[]).unwrap());
    let loaded = store.load_series().unwrap();
    assert_eq!(loaded[0].explicit_requests.len(), 1);
    assert_eq!(loaded[0].explicit_requests[0].link, "magnet:held720");
}

#[test]
fn last_failure_reason_never_promises_a_retry() {
    let mut r = req(
        "S01E03",
        "feed1",
        "Show S01E03 1080p",
        "https://x/e3.torrent",
    );
    for _ in 0..3 {
        note_request_failure(
            &mut r,
            false,
            "Could not fetch this release; it will be retried.".to_owned(),
            None,
        );
    }
    match &r.state {
        ExplicitState::Failed(reason) => {
            assert!(!reason.contains("will be retried"), "{reason}");
            assert!(reason.contains("Could not fetch"), "{reason}");
        }
        other => panic!("expected failed, got {other:?}"),
    }
}

#[test]
fn dialog_guard_sequences() {
    let mut g = DialogGuard::new();
    // Open A, start an action, close: the finished action may not reload.
    let t1 = g.opened("sa");
    let action_token = g.current();
    g.closed();
    assert!(!g.may_reload(action_token, "sa"));
    assert!(!g.result_applies(t1, "sa"));
    // Reopen A while an old action runs: old token is stale.
    let t2 = g.opened("sa");
    assert!(g.result_applies(t2, "sa"));
    assert!(!g.result_applies(t1, "sa"));
    // Action on A finishes after B was opened: must not claim the dialog.
    let t3 = g.opened("sb");
    assert!(!g.may_reload(t2, "sa"));
    assert!(g.result_applies(t3, "sb"));
    // Refresh for the open show bumps the token; refresh for another closed.
    let t4 = g.refresh("sb").expect("open show refreshes");
    assert!(g.result_applies(t4, "sb"));
    assert!(g.refresh("sa").is_none());
    // Badge: applies only for the selected show under the current token.
    assert!(g.badge_applies(t4, Some("sb"), "sb"));
    assert!(!g.badge_applies(t4, Some("sa"), "sb"));
    assert!(!g.badge_applies(t3, Some("sb"), "sb"));
}

#[test]
fn two_hundred_rows_with_many_cached_releases() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, None, 1, "j1");
    downloaded(&mut s, None, 202, "j202");
    let f = feed("https://example.com/rss");
    let mut titles: Vec<String> = (2..=201).map(|e| format!("Show E{e:02} 720p")).collect();
    for i in 0..100 {
        titles.push(format!("[G{i}] Show E100 1080p"));
    }
    let owned: Vec<&str> = titles.iter().map(String::as_str).collect();
    let result = compute_missing(&s, std::slice::from_ref(&f), &caches(&f, &owned), &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 200);
    assert_eq!(result.count(), 200);
    let e100 = list.iter().find(|e| e.key == "E100").expect("E100 row");
    assert_eq!(e100.status, MissingStatus::Available);
    assert!(e100.releases.len() > 50, "{}", e100.releases.len());
    assert!(
        e100.releases[0].title.contains("1080p"),
        "{}",
        e100.releases[0].title
    );
}

#[test]
fn follow_confirmed_again_keeps_explicit_request() {
    let id = pixeltorrent::store::series_id_for("Show");
    let mut s = Series::new(&id, "Show");
    for ep in [1u32, 2, 4] {
        downloaded(&mut s, Some(1), ep, "job1");
    }
    let f = feed("https://example.com/rss");
    let titles = ["Show S01E03 1080p"];
    set_skipped(&mut s, "S01E04", true);
    let (_dir, store) = store_with(&s, &f, &titles);
    let preset =
        pixeltorrent::quality_presets::create_preset(&store, "Combo", &QualityProfile::default())
            .unwrap();
    let mut with_preset = store.load_series().unwrap();
    with_preset[0].preset_id = Some(preset.id.clone());
    store.upsert_series(&with_preset[0]).unwrap();
    let e3 = entry(titles[0]);
    assert!(queue_explicit_download(&store, &id, &f.id, &e3.key, "S01E03", &[]).unwrap());
    let (confirmed_id, _preview) = pixeltorrent::following::confirm_follow(
        &store,
        &f.id,
        "Show",
        titles[0],
        &pixeltorrent::following::FollowOptions::default(),
        2000,
    )
    .unwrap();
    assert_eq!(confirmed_id, id);
    let loaded = store.load_series().unwrap();
    let kept = loaded.iter().find(|x| x.id == id).expect("show kept");
    assert_eq!(kept.explicit_requests.len(), 1);
    assert_eq!(kept.explicit_requests[0].episode_key, "S01E03");
    assert_eq!(kept.explicit_requests[0].state, ExplicitState::Queued);
    // The preset link and the skip survive re-following too.
    assert_eq!(kept.preset_id.as_deref(), Some(preset.id.as_str()));
    assert!(kept.skipped_episodes.contains(&"S01E04".to_owned()));
}

#[test]
fn numbering_uses_only_explicit_seasons() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 12, "j12");
    downloaded(&mut s, Some(1), 14, "j14");
    s.last_episode = Some((Some(1), 12));
    let f = feed("https://example.com/rss");
    // "- 13" states no season; the poll's next-episode hint must not turn
    // it seasonal here, so the evidence is mixed and the answer is unsure.
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show - 13 1080p"]),
        &[],
    );
    match result {
        MissingResult::Unsure(msg) => assert!(msg.contains("numbering"), "{msg}"),
        other => panic!("expected unsure, got {other:?}"),
    }
}

#[test]
fn packs_are_seasonal_evidence() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, None, 1, "j1");
    downloaded(&mut s, None, 3, "j3");
    s.episodes.insert(
        pack_key(1),
        EpisodeState {
            job_id: "packjob".to_owned(),
            title: "Show S01 Complete".to_owned(),
            ..Default::default()
        },
    );
    match compute_missing(&s, &[], &[], &[]) {
        MissingResult::Unsure(msg) => assert!(msg.contains("numbering"), "{msg}"),
        other => panic!("expected unsure, got {other:?}"),
    }
}

#[test]
fn pack_covered_season_does_not_hide_another_seasons_gap() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 300, "j300");
    s.episodes.insert(
        pack_key(1),
        EpisodeState {
            job_id: "packjob".to_owned(),
            title: "Show S01 Complete".to_owned(),
            ..Default::default()
        },
    );
    downloaded(&mut s, Some(2), 1, "k1");
    downloaded(&mut s, Some(2), 3, "k3");
    let result = compute_missing(&s, &[], &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1, "{result:?}");
    assert_eq!(list[0].key, "S02E02");
}

#[test]
fn rejected_reasons_are_given_per_release() {
    let (mut s, f) = seasonal1234();
    s.profile.min_quality = "UHD".to_owned();
    s.profile.max_resolution = "720p".to_owned();
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E03 2160p", "Show S01E03 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, MissingStatus::Rejected);
    assert!(
        list[0].explanation.contains("maximum"),
        "{}",
        list[0].explanation
    );
    assert!(
        list[0].explanation.contains("minimum"),
        "{}",
        list[0].explanation
    );
    assert_eq!(result.count(), 1);
}

#[test]
fn two_hundred_missing_rows_are_listed() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, None, 1, "j1");
    downloaded(&mut s, None, 202, "j202");
    let result = compute_missing(&s, &[], &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 200);
    assert_eq!(result.count(), 200);
    assert_eq!(list[0].key, "E02");
    assert_eq!(list[199].key, "E201");
}

/// For one scenario: every release `compute_missing_with_jobs` offers must
/// be accepted by the real Download command (`queue_explicit_download`)
/// and then actually added by the poll phase (`process_explicit_requests`).
fn assert_offers_accepted(
    s: &Series,
    f: &Feed,
    titles: &[&str],
    records: &[EpisodeRecord],
    jobs: &[JobSnap],
) {
    let result = compute_missing_with_jobs(
        s,
        std::slice::from_ref(f),
        &caches(f, titles),
        records,
        jobs,
    );
    let rows = episodes(&result).to_vec();
    assert!(!rows.is_empty(), "no rows offered");
    let mut checked = 0usize;
    for row in &rows {
        for rel in &row.releases {
            if !rel.can_download {
                assert!(
                    !rel.note.is_empty(),
                    "{} listed without a reason",
                    rel.title
                );
                continue;
            }
            let (_dir, store) = store_with(s, f, titles);
            if !records.is_empty() {
                let recs = records.to_vec();
                store
                    .transact_episode_history(|h| {
                        h.records = recs;
                        true
                    })
                    .unwrap();
            }
            let queued =
                queue_explicit_download(&store, "s1", &rel.feed_id, &rel.key, &row.key, jobs)
                    .unwrap_or_else(|e| {
                        panic!("queue rejected {} {}: {}", row.key, rel.title, e.message)
                    });
            assert!(queued, "second queue for {} {}", row.key, rel.title);
            let mut shows = store.load_series().unwrap();
            let fake = RefCell::new(FakeAdd::default());
            let outcome = run_phase(
                &mut shows,
                &HashMap::new(),
                &HashMap::new(),
                records,
                jobs,
                &fake,
            );
            assert_eq!(
                outcome.added.len(),
                1,
                "poll did not add {} with {} (failed: {:?})",
                row.key,
                rel.title,
                outcome.failed
            );
            assert_eq!(outcome.added[0].episode_key, row.key);
            checked += 1;
        }
    }
    assert!(checked > 0, "scenario offered no choices");
}

#[test]
fn every_offered_choice_is_accepted_by_download_and_poll() {
    // Single missing episode with a cached release.
    {
        let (s, f) = seasonal1234();
        assert_offers_accepted(&s, &f, &["Show S01E03 720p"], &[], &[]);
    }
    // Season pack for a missing episode.
    {
        let mut s = Series::new("s1", "Show");
        downloaded(&mut s, Some(1), 1, "j1");
        downloaded(&mut s, Some(1), 3, "j3");
        let f = feed("https://example.com/rss");
        assert_offers_accepted(&s, &f, &["[Group] Show S01 Complete (1080p)"], &[], &[]);
    }
    // Held episode: cached release and the saved held link.
    {
        let mut s = Series::new("s1", "Show");
        downloaded(&mut s, Some(1), 1, "j1");
        downloaded(&mut s, Some(1), 3, "j3");
        s.episodes.insert(
            "S01E02".to_owned(),
            EpisodeState {
                job_id: String::new(),
                title: "Show S01E02 720p".to_owned(),
                held_title: Some("Show S01E02 720p".to_owned()),
                held_link: Some("magnet:held720".to_owned()),
                pending_upgrade_until: Some(99999),
                ..Default::default()
            },
        );
        let f = feed("https://example.com/rss");
        assert_offers_accepted(&s, &f, &["Show S01E02 720p"], &[], &[]);
    }
    // Failed episode (recorded job in Error, never completed).
    {
        let s = series_with_failed_e3("deadjob", "Show S01E03 2160p");
        let f = feed("https://example.com/rss");
        let jobs = vec![JobSnap {
            id: "deadjob".to_owned(),
            state: JobSnapState::Error,
            error: Some("metadata fetch failed: timeout".to_owned()),
        }];
        assert_offers_accepted(&s, &f, &["Show S01E03 720p"], &[], &jobs);
    }
    // Failed pack: one failed row for the pack, pack release offered.
    {
        let mut s = Series::new("s1", "Show");
        downloaded(&mut s, Some(1), 1, "j1");
        downloaded(&mut s, Some(1), 3, "j3");
        s.episodes.insert(
            pack_key(1),
            EpisodeState {
                job_id: "packdead".to_owned(),
                title: "[Group] Show S01 Complete (1080p)".to_owned(),
                link: "magnet:packdead".to_owned(),
                ..Default::default()
            },
        );
        let f = feed("https://example.com/rss");
        let jobs = vec![JobSnap {
            id: "packdead".to_owned(),
            state: JobSnapState::Error,
            error: Some("boom".to_owned()),
        }];
        let result = compute_missing_with_jobs(
            &s,
            std::slice::from_ref(&f),
            &caches(&f, &["[Group] Show S01 Complete (1080p)"]),
            &[],
            &jobs,
        );
        let rows = episodes(&result);
        assert_eq!(rows.len(), 1, "{result:?}");
        assert_eq!(rows[0].key, pack_key(1));
        assert_eq!(rows[0].status, MissingStatus::Failed);
        assert_offers_accepted(&s, &f, &["[Group] Show S01 Complete (1080p)"], &[], &jobs);
    }
    // Removed before it finished: job gone, history shows never completed.
    {
        let s = series_with_failed_e3("gonejob", "Show S01E03 1080p");
        let f = feed("https://example.com/rss");
        let mut rec = record(&["S01E03"]);
        rec.job_id = "gonejob".to_owned();
        rec.removed_incomplete = true;
        let records = vec![rec];
        let result = compute_missing_with_jobs(
            &s,
            std::slice::from_ref(&f),
            &caches(&f, &["Show S01E03 720p"]),
            &records,
            &[],
        );
        let rows = episodes(&result);
        assert_eq!(rows.len(), 1, "{result:?}");
        assert_eq!(rows[0].status, MissingStatus::Removed);
        assert_offers_accepted(&s, &f, &["Show S01E03 720p"], &records, &[]);
    }
}

#[test]
fn failed_job_try_again_cycle_resumes_same_job_until_success() {
    let (mut s, _f) = seasonal1234();
    s.explicit_requests
        .push(req("S01E03", "feed1", "Show S01E03 1080p", "magnet:dead"));
    let mut fake = FakeAdd::default();
    fake.immediate.insert(
        "magnet:dead".to_owned(),
        "metadata fetch failed: timeout".to_owned(),
    );
    let fake = RefCell::new(fake);
    let mut shows = vec![s];
    // First attempt: job accepted but already in Error -> failed request
    // that keeps the job id.
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty());
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(
        shows[0].explicit_requests[0].failed_job_id,
        "job-magnet:dead"
    );
    assert!(matches!(
        shows[0].explicit_requests[0].state,
        ExplicitState::Failed(_)
    ));
    // Try again: still fails, shown again with the same job id.
    shows[0].explicit_requests[0].state = ExplicitState::Queued;
    shows[0].explicit_requests[0].attempts = 0;
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty());
    assert_eq!(
        shows[0].explicit_requests[0].failed_job_id,
        "job-magnet:dead"
    );
    // Try again: the same job now succeeds and is recorded.
    fake.borrow_mut().immediate.clear();
    shows[0].explicit_requests[0].state = ExplicitState::Queued;
    shows[0].explicit_requests[0].attempts = 0;
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert_eq!(outcome.added.len(), 1);
    assert_eq!(outcome.added[0].job_id, "job-magnet:dead");
    assert_eq!(shows[0].episodes["S01E03"].job_id, "job-magnet:dead");
    assert!(shows[0].episodes["S01E03"].explicit_choice);
}

#[test]
fn failed_request_dropped_once_episode_arrives_another_way() {
    let (mut s, f) = seasonal1234();
    let mut r = req("S01E03", &f.id, "Show S01E03 720p", "magnet:720");
    r.state = ExplicitState::Failed("boom".to_owned());
    r.attempts = 3;
    s.explicit_requests.push(r);
    // The episode arrives another way before the next poll.
    downloaded(&mut s, Some(1), 3, "arrived-job");
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty());
    assert!(outcome.failed.is_empty());
    assert!(fake.borrow().calls.is_empty());
    assert!(shows[0].explicit_requests.is_empty());
    // Saved form (reload) also has it gone.
    let reloaded = shows.clone();
    assert!(reloaded[0].explicit_requests.is_empty());
}

#[test]
fn upgrade_batch_with_pinned_and_unpinned_judges_unpinned_only() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "chosenjob");
    downloaded(&mut s, Some(1), 4, "j4");
    s.episodes.get_mut("S01E03").unwrap().explicit_choice = true;
    s.episodes.get_mut("S01E03").unwrap().title = "Show S01E03 720p".to_owned();
    s.episodes.get_mut("S01E03").unwrap().resolution = "720p".to_owned();
    s.episodes.get_mut("S01E04").unwrap().title = "Show S01E04 720p".to_owned();
    s.episodes.get_mut("S01E04").unwrap().resolution = "720p".to_owned();
    let f = feed("https://example.com/rss");
    let batch = item(&f.id, "Show S01E03-E04 1080p", "magnet:up");
    let plan = plan_for_item(&[s.clone()], std::slice::from_ref(&f), &batch, 5000).expect("owned");
    assert_eq!(plan.decision.action, JobAction::Upgrade);
    assert_eq!(plan.decision.keys, vec!["S01E04".to_owned()]);
    record_episode(
        &mut s,
        &plan.decision,
        "upjob",
        &batch.title,
        &batch.link,
        5000,
    );
    let pinned = &s.episodes["S01E03"];
    assert_eq!(pinned.job_id, "chosenjob");
    assert!(!pinned.upgraded);
    assert!(pinned.explicit_choice);
    assert_eq!(s.episodes["S01E04"].job_id, "upjob");
    assert!(s.episodes["S01E04"].upgraded);
}

#[test]
fn held_release_is_always_offered_once_alongside_cached() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 720p".to_owned(),
            held_title: Some("Show S01E02 720p".to_owned()),
            held_link: Some("magnet:held720".to_owned()),
            pending_upgrade_until: Some(99999),
            ..Default::default()
        },
    );
    let f = feed("https://example.com/rss");
    let result = compute_missing(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E02 1080p"]),
        &[],
    );
    let list = episodes(&result);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, MissingStatus::Waiting);
    let links: Vec<&str> = list[0].releases.iter().map(|r| r.link.as_str()).collect();
    assert_eq!(
        links.iter().filter(|l| **l == "magnet:held720").count(),
        1,
        "{links:?}"
    );
    assert!(links.iter().any(|l| l.contains("1080p")), "{links:?}");
}

#[test]
fn show_without_skips_or_requests_is_untouched_by_request_phase() {
    // Parity guard: with nothing skipped or requested, the request phase
    // is a no-op and a metadata failure changes no saved series state.
    let (mut s, _f) = seasonal1234();
    downloaded(&mut s, Some(1), 3, "meta-job");
    let before = s.clone();
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.added.is_empty() && outcome.failed.is_empty() && outcome.deferred.is_empty());
    assert!(outcome.dirty.is_empty());
    assert!(fake.borrow().calls.is_empty());
    assert_eq!(shows[0], before);
    // The failing job is only reflected in the list, never written back.
    let jobs = vec![JobSnap {
        id: "meta-job".to_owned(),
        state: JobSnapState::Error,
        error: Some("metadata fetch failed".to_owned()),
    }];
    let result = compute_missing_with_jobs(&shows[0], &[], &[], &[], &jobs);
    assert_eq!(result.failed_count(), 1);
    assert_eq!(shows[0], before);
}

#[test]
fn batch_covering_waiting_episode_is_held_back_then_taken_next_poll() {
    let (s, f) = seasonal1234();
    // A batch covering the waiting S01E03 plus unseen S01E05.
    let batch = item(&f.id, "Show S01E03-E05 1080p", "magnet:batch");
    let plan = plan_for_item(
        std::slice::from_ref(&s),
        std::slice::from_ref(&f),
        &batch,
        3000,
    )
    .expect("owned");
    let waiting: HashSet<(String, String)> =
        HashSet::from([("s1".to_owned(), "S01E03".to_owned())]);
    // Any-touch holds the whole batch back this poll...
    assert!(release_covers_waiting(
        &plan.decision.parsed,
        "s1",
        &waiting
    ));
    assert!(!decision_covered_by(&plan.decision, "s1", &waiting));
    // ...and once no request waits, the same batch is taken.
    let empty: HashSet<(String, String)> = HashSet::new();
    assert!(!release_covers_waiting(&plan.decision.parsed, "s1", &empty));
    assert_eq!(plan.decision.action, JobAction::Add);
}

fn snap(id: &str, state: JobSnapState, error: Option<&str>) -> JobSnap {
    JobSnap {
        id: id.to_owned(),
        state,
        error: error.map(str::to_owned),
    }
}

#[test]
fn failed_pack_known_only_from_history_gets_row_and_replacements() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    let f = feed("https://example.com/rss");
    let mut pack_rec = record(&[&pack_key(1)]);
    pack_rec.job_id = "histpack".to_owned();
    let jobs = vec![snap("histpack", JobSnapState::Error, Some("boom"))];
    let result = compute_missing_with_jobs(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["[Group] Show S01 Complete (1080p)"]),
        std::slice::from_ref(&pack_rec),
        &jobs,
    );
    let rows = episodes(&result);
    assert_eq!(rows.len(), 1, "{result:?}");
    assert_eq!(rows[0].key, pack_key(1));
    assert_eq!(rows[0].status, MissingStatus::Failed);
    assert!(rows[0]
        .releases
        .iter()
        .any(|r| r.title.contains("Complete")));
    assert_offers_accepted(
        &s,
        &f,
        &["[Group] Show S01 Complete (1080p)"],
        std::slice::from_ref(&pack_rec),
        &jobs,
    );
}

#[test]
fn saved_job_action_table() {
    use pixeltorrent::missing::saved_job_action;
    let cases = [
        (JobSnapState::Error, SavedJobAction::Resume),
        (JobSnapState::Done, SavedJobAction::Satisfied),
        (JobSnapState::Queued, SavedJobAction::Satisfied),
        (JobSnapState::Active, SavedJobAction::Satisfied),
        (JobSnapState::Checking, SavedJobAction::Satisfied),
        (JobSnapState::Paused, SavedJobAction::Drop),
    ];
    for (state, want) in cases {
        let jobs = vec![snap("jobx", state, None)];
        assert_eq!(saved_job_action("jobx", &jobs), want, "{state:?}");
    }
    assert_eq!(saved_job_action("jobx", &[]), SavedJobAction::Readd);
    assert_eq!(saved_job_action("", &[]), SavedJobAction::Readd);
}

#[test]
fn failed_only_requests_enter_phase_and_drop_when_satisfied() {
    use pixeltorrent::series_poll::requests_pending_phase;
    let (mut s, f) = seasonal1234();
    let mut r = req("S01E03", &f.id, "Show S01E03 1080p", "https://x/e3.torrent");
    r.state = ExplicitState::Failed("boom".to_owned());
    r.attempts = 3;
    s.explicit_requests.push(r);
    assert!(requests_pending_phase(std::slice::from_ref(&s)));
    // Not satisfied: untouched, nothing fetched or added, not dirty.
    let fake = RefCell::new(FakeAdd::default());
    let mut shows = vec![s.clone()];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.dirty.is_empty());
    assert!(outcome.added.is_empty() && outcome.failed.is_empty() && outcome.deferred.is_empty());
    assert!(fake.borrow().calls.is_empty());
    assert_eq!(shows[0].explicit_requests.len(), 1);
    // Satisfied by another download: dropped, saved, gone after reload.
    let mut arrived = s.clone();
    downloaded(&mut arrived, Some(1), 3, "arrived");
    let mut shows2 = vec![arrived];
    let outcome = run_phase(
        &mut shows2,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    );
    assert!(outcome.dirty.contains(&0));
    assert!(shows2[0].explicit_requests.is_empty());
    let reloaded = shows2.clone();
    assert!(reloaded[0].explicit_requests.is_empty());
    assert!(!requests_pending_phase(&reloaded));
}

#[test]
fn resume_action_needs_no_fetch_for_http_link() {
    let (mut s, f) = seasonal1234();
    let mut r = req("S01E03", &f.id, "Show S01E03 1080p", "https://x/e3.torrent");
    r.failed_job_id = "jobx".to_owned();
    r.state = ExplicitState::Queued;
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Error, Some("dead"))];
    let mut shows = vec![s];
    // No prefetched bytes: resume path needs none.
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].job_id, "jobx");
    assert!(outcome.deferred.is_empty());
}

#[test]
fn real_engine_saved_job_states_drive_saved_job_action() {
    use common::{engine_with, Fake};
    use pixeltorrent::missing::jobs_snapshot;
    let dir = fresh_dir("saved-job-action");
    // One active slot: "bb" is admitted second and stays Queued with no
    // handle, so mark_error can put it in Error (the metadata-failure path).
    let mut engine = engine_with(&dir, Fake::default(), 1);
    engine
        .add("aa".into(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "two".to_owned(), String::new())
        .unwrap();
    engine.mark_error("bb", "metadata fetch failed: timed out".into());
    let snaps = jobs_snapshot(&engine.jobs());
    assert_eq!(saved_job_action("bb", &snaps), SavedJobAction::Resume);
    pixeltorrent::commands::resume_job(&mut engine, "bb").unwrap();
    let snaps = jobs_snapshot(&engine.jobs());
    assert_ne!(saved_job_action("bb", &snaps), SavedJobAction::Resume);
    engine.pause("bb").unwrap();
    let snaps = jobs_snapshot(&engine.jobs());
    assert_eq!(saved_job_action("bb", &snaps), SavedJobAction::Drop);
}

#[test]
fn removing_unfinished_without_history_row_creates_marked_record() {
    use pixeltorrent::engine::{Engine, EngineCaps};
    use pixeltorrent::peersession::{PeerSession, Source};
    let dir = fresh_dir("remove-mark-new");
    let store = Store::open(&dir).unwrap();
    let backend = PeerSession::new_ephemeral(dir.join("data")).unwrap();
    let mut bytes =
        b"d8:announce8:http://x4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:"
            .to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    backend.remember_source(
        "bb",
        Source::TorrentBytes {
            bytes: bytes.clone(),
        },
    );
    let mut engine = Engine::new(
        backend,
        store.clone(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    // Tracked episode, but NO history row for the job yet.
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "other");
    downloaded(&mut s, Some(1), 2, "other");
    downloaded(&mut s, Some(1), 3, "bb");
    downloaded(&mut s, Some(1), 4, "other");
    store.upsert_series(&s).unwrap();
    let report = pixeltorrent::commands::remove_jobs_with_history(
        &mut engine,
        &store,
        &["bb".to_string()],
        false,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let loaded = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        _ => panic!("history should load"),
    };
    let rec = loaded
        .records
        .iter()
        .find(|r| r.job_id == "bb")
        .expect("row created for tracked job");
    assert!(rec.removed_incomplete);
    assert_eq!(rec.episode_keys, vec!["S01E03".to_owned()]);
    assert_eq!(rec.series_id, "s1");
    // And the list calls it Removed.
    let records = vec![rec.clone()];
    let result = compute_missing_with_jobs(&s, &[], &[], &records, &[]);
    let rows = episodes(&result);
    assert_eq!(rows.len(), 1, "{result:?}");
    assert_eq!(rows[0].status, MissingStatus::Removed);
}

#[test]
fn completion_and_readd_clear_the_removed_mark() {
    use pixeltorrent::history::EpisodeHistory;
    let mut h = EpisodeHistory::default();
    let mut rec = record(&["S01E03"]);
    rec.job_id = "bb".to_owned();
    rec.removed_incomplete = true;
    h.records.push(rec);
    // Completing clears the mark.
    assert!(h.mark_completed("bb", Some(999), None, None));
    let rec = &h.records[0];
    assert_eq!(rec.completed_at, Some(999));
    assert!(!rec.removed_incomplete);
    // Re-adding the same torrent clears it too (dedup path).
    let mut marked = record(&["S01E03"]);
    marked.job_id = "cc".to_owned();
    marked.removed_incomplete = true;
    h.records.push(marked);
    let again = record(&["S01E03"]);
    let mut again = again;
    again.job_id = "cc".to_owned();
    assert!(h.record_download(again));
    let rec = h.records.iter().find(|r| r.job_id == "cc").unwrap();
    assert!(!rec.removed_incomplete);
}

#[test]
fn satisfied_saved_job_links_episode_without_adding() {
    // Entry points at a different (failed) job; the saved job finished
    // elsewhere in the engine: link to it, no new add.
    let mut s = series_with_failed_e3("jobB", "Show S01E03 1080p");
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![
        snap("jobB", JobSnapState::Error, Some("boom")),
        snap("jobx", JobSnapState::Done, None),
    ];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    // Recorded completely against the existing job, through the normal
    // success outcome (worker writes the history record from it).
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].job_id, "jobx");
    assert!(fake.borrow().calls.is_empty());
    assert_eq!(shows[0].episodes["S01E03"].job_id, "jobx");
    assert!(shows[0].explicit_requests.is_empty());
}

#[test]
fn satisfied_saved_job_creates_entry_when_missing() {
    let (mut s, _f) = seasonal1234();
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Done, None)];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert!(fake.borrow().calls.is_empty());
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].job_id, "jobx");
    assert_eq!(shows[0].episodes["S01E03"].job_id, "jobx");
    assert!(shows[0].explicit_requests.is_empty());
}

#[test]
fn paused_saved_job_drops_request_without_adding() {
    let mut s = series_with_failed_e3("jobx", "Show S01E03 1080p");
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Paused, None)];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert!(outcome.added.is_empty() && outcome.failed.is_empty());
    assert!(fake.borrow().calls.is_empty());
    assert!(shows[0].explicit_requests.is_empty());
    // The paused job itself is untouched.
    assert_eq!(shows[0].episodes["S01E03"].job_id, "jobx");
}

#[test]
fn resume_magnet_saved_job_needs_no_fetch() {
    let (mut s, _f) = seasonal1234();
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Error, Some("dead"))];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].job_id, "jobx");
    assert!(outcome.deferred.is_empty());
}

#[test]
fn same_link_on_two_feeds_is_offered_once() {
    let (s, f1) = seasonal1234();
    let f2 = feed("https://example.com/other");
    let make = |_feed: &Feed| CachedEntry {
        title: "Show S01E03 720p".to_owned(),
        link: "magnet:same".to_owned(),
        time: 1000,
        key: "magnet:same".to_owned(),
    };
    let _ = (&f1, &f2);
    let caches = vec![
        (f1.id.clone(), vec![make(&f1)]),
        (f2.id.clone(), vec![make(&f2)]),
    ];
    let result = compute_missing(&s, &[f1.clone(), f2.clone()], &caches, &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1, "{result:?}");
    assert_eq!(list[0].releases.len(), 1, "{:?}", list[0].releases);
}

#[test]
fn held_release_rejected_by_current_profile_is_listed_with_reason() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    s.profile.max_resolution = "720p".to_owned();
    s.episodes.insert(
        "S01E02".to_owned(),
        EpisodeState {
            job_id: String::new(),
            title: "Show S01E02 1080p".to_owned(),
            held_title: Some("Show S01E02 1080p".to_owned()),
            held_link: Some("magnet:held1080".to_owned()),
            pending_upgrade_until: Some(99999),
            ..Default::default()
        },
    );
    let result = compute_missing(&s, &[], &[], &[]);
    let list = episodes(&result);
    assert_eq!(list.len(), 1, "{result:?}");
    assert_eq!(list[0].status, MissingStatus::Waiting);
    let held = list[0]
        .releases
        .iter()
        .find(|r| r.link == "magnet:held1080")
        .expect("held release listed");
    assert!(held.note.contains("maximum"), "{}", held.note);
    assert!(!held.can_download);
}

#[test]
fn reservation_uses_full_release_coverage() {
    let waiting: HashSet<(String, String)> =
        HashSet::from([("s1".to_owned(), "S01E03".to_owned())]);
    let batch = pixeltorrent::release::parse("Show S01E01-E05 1080p");
    assert!(release_covers_waiting(&batch, "s1", &waiting));
    let pack = pixeltorrent::release::parse("[Group] Show S01 Complete (1080p)");
    assert!(release_covers_waiting(&pack, "s1", &waiting));
    assert!(!release_covers_waiting(&pack, "other-show", &waiting));
    let other_batch = pixeltorrent::release::parse("Show S01E07-E09 1080p");
    assert!(!release_covers_waiting(&other_batch, "s1", &waiting));
}

#[test]
fn clear_scanned_backfill_rules() {
    let mut snapshot = Series::new("s1", "Show");
    snapshot.backfill = true;
    // Scanned this poll, follow choice unchanged: clears in locked phase.
    let working = snapshot.clone();
    let pre_fetch = {
        let mut p = snapshot.clone();
        p.backfill = false; // the scan copy's flag, cleared by backfill_links
        p
    };
    let mut shows = vec![working];
    let dirty = clear_scanned_backfill(
        &mut shows,
        std::slice::from_ref(&pre_fetch),
        &["s1".to_string()],
    );
    assert_eq!(dirty, vec![0]);
    assert!(!shows[0].backfill);
    // Followed again during the fetch with another starting point: keep.
    let mut working2 = snapshot.clone();
    working2.follow_start = FollowStart::FromEpisode;
    let mut shows2 = vec![working2];
    let dirty2 = clear_scanned_backfill(
        &mut shows2,
        std::slice::from_ref(&pre_fetch),
        &["s1".to_string()],
    );
    assert!(dirty2.is_empty());
    assert!(shows2[0].backfill);
    // Not scanned: untouched.
    let mut shows3 = vec![snapshot.clone()];
    assert!(clear_scanned_backfill(&mut shows3, std::slice::from_ref(&pre_fetch), &[]).is_empty());
    assert!(shows3[0].backfill);
}

#[test]
fn held_back_item_taken_next_poll_after_request_done() {
    // Show without backfill: the cache item reached the queue from an
    // earlier follow. Poll 1: waiting request defers, item held back.
    // Poll 2: request completes first, then the queued item is taken.
    // An unrelated cached release is never taken.
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 4, "j4");
    s.explicit_requests.push(req(
        "S01E03",
        "feed1",
        "Show S01E03 720p",
        "https://x/e3.torrent",
    ));
    let f = feed("https://example.com/rss");
    let titles = ["Show S01E03 720p", "Show S01E05 720p"];
    let (_dir, store) = store_with(&s, &f, &titles);
    let cache_e3 = entry(titles[0]);
    let queued = pixeltorrent::series::PendingRelease {
        feed_id: f.id.clone(),
        title: cache_e3.title.clone(),
        link: cache_e3.link.clone(),
        key: cache_e3.key.clone(),
        time: 1000,
    };
    let mut with_queue = store.load_series().unwrap();
    with_queue[0].follow_queue.push(queued);
    store.upsert_series(&with_queue[0]).unwrap();
    let snapshot = with_queue;
    let series_list = snapshot.clone();
    let fake = RefCell::new(FakeAdd::default());
    let (mut working, outcome) = run_locked_phase(
        &store,
        &snapshot,
        &series_list,
        &[],
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(outcome.deferred.len(), 1);
    let waiting: HashSet<(String, String)> =
        HashSet::from([("s1".to_owned(), "S01E03".to_owned())]);
    let auto = item(&f.id, titles[0], &cache_e3.link);
    let plan = plan_for_item(&working, std::slice::from_ref(&f), &auto, 3000).expect("owned");
    assert!(release_covers_waiting(
        &plan.decision.parsed,
        "s1",
        &waiting
    ));
    // Already queued exact: nothing pushed, entry stays for next poll.
    let live_item = NewLink {
        feed_id: f.id.clone(),
        link: cache_e3.link.clone(),
        title: cache_e3.title.clone(),
        key: cache_e3.key.clone(),
        time: 1000,
    };
    assert!(!queue_held_back_item(&mut working[0], &live_item));
    let problems = save_poll_shows(&store, &working, &[0]);
    assert!(problems.is_empty(), "{problems:?}");
    let reloaded = store.load_series().unwrap();
    assert!(!reloaded[0].backfill);
    assert_eq!(reloaded[0].follow_queue.len(), 1);
    assert!(!reloaded[0].episodes.contains_key("S01E05"));

    // Poll 2: request completes; the queued item is then handled exact.
    let snapshot2 = reloaded.clone();
    let series_list2 = snapshot2.clone();
    let mut prefetched = HashMap::new();
    prefetched.insert("https://x/e3.torrent".to_owned(), vec![1, 2, 3]);
    let (mut working2, outcome2) = run_locked_phase(
        &store,
        &snapshot2,
        &series_list2,
        &[],
        &prefetched,
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(outcome2.added.len(), 1);
    assert!(working2[0].explicit_requests.is_empty());
    let exact: HashSet<(String, String, String, String)> = HashSet::from([(
        f.id.clone(),
        cache_e3.key.clone(),
        cache_e3.link.clone(),
        cache_e3.title.clone(),
    )]);
    let dirty = clear_follow_queue_exact(&mut working2, &exact);
    assert_eq!(dirty, vec![0]);
    let problems = save_poll_shows(&store, &working2, &dirty);
    assert!(problems.is_empty(), "{problems:?}");
    let reloaded2 = store.load_series().unwrap();
    assert!(reloaded2[0].follow_queue.is_empty());
    assert!(reloaded2[0].episodes.contains_key("S01E03"));
    assert!(!reloaded2[0].episodes.contains_key("S01E05"));
}

#[test]
fn pack_note_ignores_failed_single_episode_season() {
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    downloaded(&mut s, Some(2), 1, "deadjob");
    let f = feed("https://example.com/rss");
    let jobs = vec![snap("deadjob", JobSnapState::Error, Some("boom"))];
    let result = compute_missing_with_jobs(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["[Group] Show S01 Complete S02 Complete (1080p)"]),
        &[],
        &jobs,
    );
    let list = episodes(&result);
    let rel = list[0]
        .releases
        .iter()
        .find(|r| r.title.contains("Complete"))
        .expect("pack offered");
    assert!(!rel.note.contains("already have"), "{}", rel.note);
}

#[test]
fn request_attempted_during_fetch_failure_marks_attempt_on_disk() {
    let (s, f) = seasonal1234();
    let e3 = entry("Show S01E03 1080p");
    let (_dir, store) = store_with(&s, &f, &["Show S01E03 1080p"]);
    let snapshot = store.load_series().unwrap();
    let series_list = snapshot.clone();
    // Request queued during the fetch (only on disk now).
    assert!(queue_explicit_download(&store, "s1", &f.id, &e3.key, "S01E03", &[]).unwrap());
    let mut fake = FakeAdd::default();
    fake.errors
        .insert(e3.link.clone(), "invalid torrent".to_owned());
    let fake = RefCell::new(fake);
    let (working, outcome) = run_locked_phase(
        &store,
        &snapshot,
        &series_list,
        &[],
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(working[0].explicit_requests[0].attempts, 1);
    let reloaded = store.load_series().unwrap();
    assert_eq!(reloaded[0].explicit_requests.len(), 1);
    match &reloaded[0].explicit_requests[0].state {
        ExplicitState::Failed(reason) => assert!(reason.contains("invalid"), "{reason}"),
        other => panic!("expected failed, got {other:?}"),
    }
    assert_eq!(reloaded[0].explicit_requests[0].attempts, 1);
}

#[test]
fn retry_clicked_during_fetch_succeeds_and_request_is_gone() {
    let (mut s, f) = seasonal1234();
    let mut r = req("S01E03", &f.id, "Show S01E03 1080p", "magnet:e3");
    r.state = ExplicitState::Failed("boom".to_owned());
    r.attempts = 3;
    s.explicit_requests.push(r);
    let e3 = entry("Show S01E03 1080p");
    let (_dir, store) = store_with(&s, &f, &["Show S01E03 1080p"]);
    let snapshot = store.load_series().unwrap();
    let series_list = snapshot.clone();
    // Retry clicked during the fetch: disk copy is Queued again.
    assert!(retry_explicit_request(&store, "s1", "S01E03").unwrap());
    let fake = RefCell::new(FakeAdd::default());
    let (_working, outcome) = run_locked_phase(
        &store,
        &snapshot,
        &series_list,
        &[],
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(outcome.added.len(), 1);
    let reloaded = store.load_series().unwrap();
    assert!(reloaded[0].explicit_requests.is_empty());
    assert!(reloaded[0].episodes.contains_key("S01E03"));
    let _ = e3;
}

#[test]
fn quality_change_remove_and_restore_during_fetch_use_fresh_state() {
    // Quality changed during fetch: fresh profile wins.
    {
        let (s, f) = seasonal1234();
        let (_dir, store) = store_with(&s, &f, &[]);
        let snapshot = store.load_series().unwrap();
        let series_list = snapshot.clone();
        let preset = pixeltorrent::quality_presets::create_preset(
            &store,
            "Combo",
            &QualityProfile {
                max_resolution: "720p".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut changed = store.load_series().unwrap();
        changed[0].profile.max_resolution = "720p".to_owned();
        changed[0].preset_id = Some(preset.id.clone());
        store.save_series(&changed).unwrap();
        let (working, _early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
        assert_eq!(working[0].profile.max_resolution, "720p");
        assert_eq!(working[0].preset_id.as_deref(), Some(preset.id.as_str()));
    }
    // Show removed during fetch: not processed, not resurrected.
    {
        let (mut s, f) = seasonal1234();
        s.explicit_requests
            .push(req("S01E03", &f.id, "Show S01E03 1080p", "magnet:e3"));
        let (_dir, store) = store_with(&s, &f, &[]);
        let snapshot = store.load_series().unwrap();
        let series_list = snapshot.clone();
        store.save_series(&[]).unwrap();
        let (working, _early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
        assert!(working.is_empty());
        let fake = RefCell::new(FakeAdd::default());
        let mut shows = working;
        let outcome = process_explicit_requests(
            &mut shows,
            &HashMap::new(),
            &HashMap::new(),
            &[],
            &[],
            2000,
            &mut fake_adder(&fake),
        );
        assert!(outcome.added.is_empty() && fake.borrow().calls.is_empty());
        assert!(store.load_series().unwrap().is_empty());
    }
    // Restore during fetch: restored copy is the one used.
    {
        let (s, f) = seasonal1234();
        let (_dir, store) = store_with(&s, &f, &[]);
        let snapshot = store.load_series().unwrap();
        let series_list = snapshot.clone();
        let mut restored = snapshot.clone();
        restored[0].title = "Restored Show".to_owned();
        restored[0].profile.min_quality = "UHD".to_owned();
        store.save_series(&restored).unwrap();
        let (working, _early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
        assert_eq!(working[0].title, "Restored Show");
        assert_eq!(working[0].profile.min_quality, "UHD");
    }
}

#[test]
fn load_failure_under_lock_saves_nothing_and_next_poll_works() {
    let (s, f) = seasonal1234();
    let (dir, store) = store_with(&s, &f, &[]);
    let snapshot = store.load_series().unwrap();
    let series_list = snapshot.clone();
    let path = dir.join("series.json");
    let good_bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"not json").unwrap();
    let corrupted = std::fs::read(&path).unwrap();
    let err = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap_err();
    assert!(!err.to_string().is_empty());
    // Nothing was written based on the failed load.
    assert_eq!(std::fs::read(&path).unwrap(), corrupted);
    // Repair the file (as a restore/retry would); next poll proceeds.
    std::fs::write(&path, &good_bytes).unwrap();
    let (working, _early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
    assert_eq!(working, snapshot);
}

#[test]
fn early_save_failure_and_user_edit_during_fetch_both_on_disk() {
    let (mut s, f) = seasonal1234();
    s.follow_queue.push(pixeltorrent::series::PendingRelease {
        feed_id: f.id.clone(),
        title: "Show S01E03 1080p".to_owned(),
        link: "magnet:e3".to_owned(),
        key: "magnet:e3".to_owned(),
        time: 1000,
    });
    let (_dir, store) = store_with(&s, &f, &[]);
    // Baseline after early saves: queue entry still on disk (save failed).
    let snapshot = store.load_series().unwrap();
    // Poll copy has the prune applied.
    let mut series_list = snapshot.clone();
    series_list[0].follow_queue.clear();
    // User skip lands on disk during the fetch.
    set_episode_skipped(&store, "s1", "S01E04", true, &[]).unwrap();
    let (working, early) =
        begin_poll_phase(&store, &snapshot, &series_list, &["s1".to_string()]).unwrap();
    assert_eq!(early, vec![0]);
    assert!(working[0].follow_queue.is_empty());
    assert!(working[0].skipped_episodes.contains(&"S01E04".to_owned()));
    let problems = save_poll_shows(&store, &working, &early);
    assert!(problems.is_empty(), "{problems:?}");
    let reloaded = store.load_series().unwrap();
    assert!(reloaded[0].follow_queue.is_empty());
    assert!(reloaded[0].skipped_episodes.contains(&"S01E04".to_owned()));
}

#[test]
fn poll_without_skips_or_requests_saves_same_series_as_before() {
    let (s, f) = seasonal1234();
    let (dir, store) = store_with(&s, &f, &[]);
    let snapshot = store.load_series().unwrap();
    let mut series_list = snapshot.clone();
    downloaded(&mut series_list[0], Some(1), 5, "poll-job");
    series_list[0].last_episode = Some((Some(1), 5));
    let fake = RefCell::new(FakeAdd::default());
    let (mut working, early) = begin_poll_phase(&store, &snapshot, &series_list, &[]).unwrap();
    assert!(early.is_empty());
    let mut add = fake_adder(&fake);
    let outcome = process_explicit_requests(
        &mut working,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        2000,
        &mut add,
    );
    assert!(outcome.added.is_empty() && outcome.failed.is_empty() && outcome.deferred.is_empty());
    assert!(outcome.dirty.is_empty());
    assert!(fake.borrow().calls.is_empty());
    // Intake then records its episode on the same copy and saves it as-is.
    downloaded(&mut working[0], Some(1), 5, "poll-job");
    working[0].last_episode = Some((Some(1), 5));
    let problems = save_poll_shows(&store, &working, &[0]);
    assert!(problems.is_empty(), "{problems:?}");
    let reloaded = store.load_series().unwrap();
    let mut expected = s.clone();
    downloaded(&mut expected, Some(1), 5, "poll-job");
    expected.last_episode = Some((Some(1), 5));
    assert_eq!(reloaded[0], expected);
    // On-disk JSON (minus this branch's additive fields) is unchanged in shape.
    let text = std::fs::read_to_string(dir.join("series.json")).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    fn strip(map: &mut serde_json::Map<String, serde_json::Value>) {
        map.remove("skipped_episodes");
        map.remove("explicit_requests");
        if let Some(eps) = map.get_mut("episodes").and_then(|e| e.as_object_mut()) {
            for ep in eps.values_mut() {
                if let serde_json::Value::Object(ep_map) = ep {
                    ep_map.remove("explicit_choice");
                }
            }
        }
    }
    if let serde_json::Value::Object(map) = &mut value {
        for show in map.values_mut() {
            if let serde_json::Value::Object(show_map) = show {
                strip(show_map);
            }
        }
    }
    let mut expected_value = serde_json::to_value(&expected).unwrap();
    if let serde_json::Value::Object(map) = &mut expected_value {
        strip(map);
    }
    let expected_map = {
        let mut m = serde_json::Map::new();
        m.insert(expected.id.clone(), expected_value);
        serde_json::Value::Object(m)
    };
    assert_eq!(value, expected_map);
}

#[test]
fn unowned_action_derived_from_worker_inputs() {
    // Derivation shared with the worker: was-owned is judged on the
    // pre-fetch shows; a live item is never Follow-only.
    let f = feed("https://example.com/rss");
    let mut owned_show = Series::new("s1", "Show");
    owned_show.feed_urls = vec![f.url.clone()];
    let owned = vec![owned_show];
    let mut scoped_show = Series::new("s2", "Show");
    scoped_show.feed_urls = vec!["https://example.com/other".to_owned()];
    let scoped = vec![scoped_show];
    let link = item(&f.id, "Show S01E03 1080p", "magnet:show");
    let key = (f.id.clone(), link.key.clone());
    let feeds = std::slice::from_ref(&f);
    let action = |followed: &[Series], rule: bool, live: bool, follow_only: bool| {
        let marked: HashSet<(String, String)> = HashSet::from([key.clone()]);
        let none: HashSet<(String, String)> = HashSet::new();
        unowned_action_for(
            followed,
            feeds,
            &link,
            if live { &marked } else { &none },
            if follow_only { &marked } else { &none },
            rule,
        )
    };
    // Was owned, no rule: live is never Follow-only, so it is left unseen.
    assert_eq!(
        action(&owned, false, true, true),
        UnownedAction::DropUnstaged
    );
    assert_eq!(
        action(&owned, false, true, false),
        UnownedAction::DropUnstaged
    );
    assert_eq!(
        action(&owned, false, false, true),
        UnownedAction::DropHandled
    );
    for live in [false, true] {
        for follow_only in [false, true] {
            // Was owned and a rule matches: the rule decides.
            assert_eq!(
                action(&owned, true, live, follow_only),
                UnownedAction::LegacyRules,
                "owned, rule, live={live}, follow_only={follow_only}"
            );
            // Not owned before the fetch: the rule decides, whatever else.
            for rule in [false, true] {
                assert_eq!(
                    action(&scoped, rule, live, follow_only),
                    UnownedAction::LegacyRules,
                    "not owned, rule={rule}, live={live}, follow_only={follow_only}"
                );
            }
        }
    }
}

#[test]
fn follow_queue_clear_matches_exact_entry_only() {
    let mut s = Series::new("s1", "Show");
    let entry = |link: &str| pixeltorrent::series::PendingRelease {
        feed_id: "feed1".to_owned(),
        title: format!("Show {link}"),
        link: link.to_owned(),
        key: "key1".to_owned(),
        time: 1000,
    };
    s.follow_queue.push(entry("magnet:old"));
    // Replacement made during the fetch: same feed/key, new link+title.
    s.follow_queue[0] = entry("magnet:new");
    let done: HashSet<(String, String, String, String)> = HashSet::from([(
        "feed1".to_owned(),
        "key1".to_owned(),
        "magnet:old".to_owned(),
        "Show magnet:old".to_owned(),
    )]);
    let dirty = clear_follow_queue_exact(&mut [s.clone()], &done);
    assert!(dirty.is_empty());
    let mut shows = vec![s];
    let dirty = clear_follow_queue_exact(&mut shows, &done);
    assert!(dirty.is_empty(), "replacement must stay queued");
    assert_eq!(shows[0].follow_queue.len(), 1);
    assert_eq!(shows[0].follow_queue[0].link, "magnet:new");
    // Exact entry handled: removed.
    let done_new: HashSet<(String, String, String, String)> = HashSet::from([(
        "feed1".to_owned(),
        "key1".to_owned(),
        "magnet:new".to_owned(),
        "Show magnet:new".to_owned(),
    )]);
    let dirty = clear_follow_queue_exact(&mut shows, &done_new);
    assert_eq!(dirty, vec![0]);
    assert!(shows[0].follow_queue.is_empty());
}

#[test]
fn resume_recheck_reads_job_state_after_resume() {
    use common::{engine_with, Fake};
    use pixeltorrent::missing::jobs_snapshot;
    let dir = fresh_dir("resume-recheck");
    let mut engine = engine_with(&dir, Fake::default(), 1);
    engine
        .add("aa".into(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "two".to_owned(), String::new())
        .unwrap();
    engine.mark_error("bb", "metadata fetch failed: timed out".into());
    let snaps = jobs_snapshot(&engine.jobs());
    let bb_before = snaps.iter().find(|j| j.id == "bb").unwrap();
    assert_eq!(bb_before.state, JobSnapState::Error);
    // Straight back to Error after an Ok resume: failure with its reason.
    assert_eq!(
        resume_immediate_error(Ok(()), Some(bb_before)).as_deref(),
        Some("metadata fetch failed: timed out")
    );
    // Resume error itself: failure with that reason.
    assert_eq!(
        resume_immediate_error(Err("unknown job".to_owned()), None).as_deref(),
        Some("unknown job")
    );
    // Real resume: job leaves Error, recheck finds no error.
    pixeltorrent::commands::resume_job(&mut engine, "bb").unwrap();
    let snaps = jobs_snapshot(&engine.jobs());
    let bb_after = snaps.iter().find(|j| j.id == "bb").unwrap();
    assert_eq!(resume_immediate_error(Ok(()), Some(bb_after)), None);
}

#[test]
fn satisfied_job_for_other_episode_does_not_link() {
    // Saved job finished, but for a different episode than requested:
    // decision does not cover the request -> fails with a reason, entry
    // untouched.
    let (mut s, _f) = seasonal1234();
    let mut r = req("S01E03", "feed1", "Show S01E05 1080p", "magnet:e5");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Done, None)];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert!(outcome.added.is_empty(), "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1);
    assert!(
        outcome.failed[0].reason_text.contains("does not contain"),
        "{}",
        outcome.failed[0].reason_text
    );
    assert!(!shows[0].episodes.contains_key("S01E03"));
    assert_eq!(shows[0].explicit_requests[0].failed_job_id, "jobx");
}

#[test]
fn satisfied_job_rejected_by_current_settings_fails_with_reason() {
    let (mut s, _f) = seasonal1234();
    s.profile.max_resolution = "720p".to_owned();
    let mut r = req("S01E03", "feed1", "Show S01E03 1080p", "magnet:e3");
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Done, None)];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert!(outcome.added.is_empty(), "{outcome:?}");
    assert_eq!(outcome.failed.len(), 1);
    assert!(
        outcome.failed[0].reason_text.contains("maximum"),
        "{}",
        outcome.failed[0].reason_text
    );
    assert!(!shows[0].episodes.contains_key("S01E03"));
}

#[test]
fn satisfied_normal_case_records_entry_field_by_field() {
    let (mut s, _f) = seasonal1234();
    let mut r = req(
        "S01E03",
        "feed1",
        "[Group] Show S01E03 1080p HEVC",
        "magnet:e3",
    );
    r.failed_job_id = "jobx".to_owned();
    s.explicit_requests.push(r);
    let fake = RefCell::new(FakeAdd::default());
    let jobs = vec![snap("jobx", JobSnapState::Done, None)];
    let mut shows = vec![s];
    let outcome = run_phase(
        &mut shows,
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &jobs,
        &fake,
    );
    assert!(fake.borrow().calls.is_empty());
    assert_eq!(outcome.added.len(), 1, "{outcome:?}");
    assert_eq!(outcome.added[0].job_id, "jobx");
    assert_eq!(outcome.added[0].decision.keys, vec!["S01E03".to_owned()]);
    let st = &shows[0].episodes["S01E03"];
    assert_eq!(st.job_id, "jobx");
    assert_eq!(st.title, "[Group] Show S01E03 1080p HEVC");
    assert_eq!(st.link, "magnet:e3");
    assert_eq!(st.group, "Group");
    assert_eq!(st.resolution, "1080p");
    assert_eq!(st.video_codec, "HEVC");
    assert!(st.explicit_choice);
    assert!(shows[0].explicit_requests.is_empty());
}

#[test]
fn removing_shared_torrent_marks_each_show_separately() {
    use pixeltorrent::engine::{Engine, EngineCaps};
    use pixeltorrent::peersession::{PeerSession, Source};
    let dir = fresh_dir("remove-shared");
    let store = Store::open(&dir).unwrap();
    let backend = PeerSession::new_ephemeral(dir.join("data")).unwrap();
    let mut bytes =
        b"d8:announce8:http://x4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:"
            .to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    backend.remember_source(
        "bb",
        Source::TorrentBytes {
            bytes: bytes.clone(),
        },
    );
    let mut engine = Engine::new(
        backend,
        store.clone(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    // Two shows track the same torrent job for the same episode key.
    let mut sa = Series::new("sa", "ShowA");
    downloaded(&mut sa, Some(1), 3, "bb");
    let mut sb = Series::new("sb", "ShowB");
    downloaded(&mut sb, Some(1), 3, "bb");
    store.upsert_series(&sa).unwrap();
    store.upsert_series(&sb).unwrap();
    // Only show A has a history row so far.
    store
        .transact_episode_history(|h| {
            let mut rec = record(&["S01E03"]);
            rec.series_id = "sa".to_owned();
            rec.job_id = "bb".to_owned();
            h.records.push(rec);
            true
        })
        .unwrap();
    let report = pixeltorrent::commands::remove_jobs_with_history(
        &mut engine,
        &store,
        &["bb".to_string()],
        false,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let loaded = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        _ => panic!("history should load"),
    };
    let ra = loaded
        .records
        .iter()
        .find(|r| r.series_id == "sa" && r.job_id == "bb")
        .expect("A row");
    assert!(ra.removed_incomplete);
    assert_eq!(ra.episode_keys, vec!["S01E03".to_owned()]);
    let rb = loaded
        .records
        .iter()
        .find(|r| r.series_id == "sb" && r.job_id == "bb")
        .expect("B row created");
    assert!(rb.removed_incomplete);
    assert_eq!(rb.episode_keys, vec!["S01E03".to_owned()]);
}

#[test]
fn removal_marks_history_only_unfinished_rows_too() {
    // Union: a show tracking the job without a history row (seeded and
    // marked) and a show with only an unfinished history row (marked,
    // not seeded over). A completed row for a third show stays unmarked.
    use pixeltorrent::engine::{Engine, EngineCaps};
    use pixeltorrent::peersession::{PeerSession, Source};
    let dir = fresh_dir("remove-history-only");
    let store = Store::open(&dir).unwrap();
    let backend = PeerSession::new_ephemeral(dir.join("data")).unwrap();
    let mut bytes =
        b"d8:announce8:http://x4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:"
            .to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    backend.remember_source(
        "bb",
        Source::TorrentBytes {
            bytes: bytes.clone(),
        },
    );
    let mut engine = Engine::new(
        backend,
        store.clone(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    let mut sa = Series::new("sa", "ShowA");
    downloaded(&mut sa, Some(1), 3, "bb");
    store.upsert_series(&sa).unwrap();
    // sb has no tracked episode for bb, only an unfinished history row.
    let mut sb = Series::new("sb", "ShowB");
    downloaded(&mut sb, Some(1), 1, "other");
    store.upsert_series(&sb).unwrap();
    let mut sc = Series::new("sc", "ShowC");
    downloaded(&mut sc, Some(1), 1, "other");
    store.upsert_series(&sc).unwrap();
    store
        .transact_episode_history(|h| {
            let mut rb = record(&["S01E05"]);
            rb.series_id = "sb".to_owned();
            rb.job_id = "bb".to_owned();
            h.records.push(rb);
            let mut rc = record(&["S01E02"]);
            rc.series_id = "sc".to_owned();
            rc.job_id = "bb".to_owned();
            rc.completed_at = Some(500);
            h.records.push(rc);
            true
        })
        .unwrap();
    let report = pixeltorrent::commands::remove_jobs_with_history(
        &mut engine,
        &store,
        &["bb".to_string()],
        false,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    let loaded = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        _ => panic!("history should load"),
    };
    let ra = loaded
        .records
        .iter()
        .find(|r| r.series_id == "sa" && r.job_id == "bb")
        .expect("A row seeded");
    assert!(ra.removed_incomplete);
    let rb = loaded
        .records
        .iter()
        .find(|r| r.series_id == "sb" && r.job_id == "bb")
        .expect("B history-only row");
    assert!(rb.removed_incomplete);
    assert_eq!(rb.episode_keys, vec!["S01E05".to_owned()]);
    let rc = loaded
        .records
        .iter()
        .find(|r| r.series_id == "sc" && r.job_id == "bb")
        .expect("C completed row");
    assert!(!rc.removed_incomplete);
}

#[test]
fn pack_note_counts_history_only_downloaded_episodes() {
    // Season 2's only downloaded episode exists solely as a completed
    // history record (no tracked entry): the note must still claim it.
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 3, "j3");
    let f = feed("https://example.com/rss");
    let records = vec![completed_record("histjob", &["S02E01"])];
    let result = compute_missing_with_jobs(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["[Group] Show S01 Complete S02 Complete (1080p)"]),
        &records,
        &[],
    );
    let list = episodes(&result);
    let rel = list[0]
        .releases
        .iter()
        .find(|r| r.title.contains("Complete"))
        .expect("pack offered");
    assert!(rel.note.contains("season 2"), "{}", rel.note);
    assert!(rel.note.contains("already have"), "{}", rel.note);
}

/// One follow-scan poll through the worker's lib functions, asserting
/// only what is on disk afterwards: store-phase scan, then locked-phase
/// load (`begin_poll_phase`), scanned-flag clear, save, reload check by
/// the returned load in callers.
fn follow_scan_poll(store: &Store, f: &Feed, live: &[NewLink]) -> Vec<NewLink> {
    let mut series_list = store.load_series().unwrap();
    let snapshot = series_list.clone();
    let caches = store.load_all_entry_caches().unwrap();
    let (extra, cleared) = pixeltorrent::series_poll::backfill_links(
        &mut series_list,
        std::slice::from_ref(f),
        &caches,
        live,
    );
    let scanned_ids: Vec<String> = cleared.iter().map(|&i| series_list[i].id.clone()).collect();
    let (mut working, _early) = begin_poll_phase(store, &snapshot, &series_list, &[]).unwrap();
    let dirty = clear_scanned_backfill(&mut working, &snapshot, &scanned_ids);
    let problems = save_poll_shows(store, &working, &dirty);
    assert!(problems.is_empty(), "{problems:?}");
    extra
}

fn second_scan_items(store: &Store, f: &Feed) -> Vec<NewLink> {
    let mut series_list = store.load_series().unwrap();
    let caches = store.load_all_entry_caches().unwrap();
    let (extra, _cleared) = pixeltorrent::series_poll::backfill_links(
        &mut series_list,
        std::slice::from_ref(f),
        &caches,
        &[],
    );
    extra
}

fn flagged_show() -> Series {
    let mut s = Series::new("s1", "Show");
    s.backfill = true;
    downloaded(&mut s, Some(1), 1, "j1");
    downloaded(&mut s, Some(1), 2, "j2");
    s
}

#[test]
fn follow_scan_clears_flag_after_one_poll_in_every_case() {
    let f = feed("https://example.com/rss");
    // Empty cache: nothing found, flag still off after one poll.
    {
        let (_d, store) = store_with(&flagged_show(), &f, &[]);
        assert!(follow_scan_poll(&store, &f, &[]).is_empty());
        assert!(!store.load_series().unwrap()[0].backfill);
        assert!(second_scan_items(&store, &f).is_empty());
    }
    // Only live overlaps: the cached release is already live this poll.
    {
        let (_d, store) = store_with(&flagged_show(), &f, &["Show S01E03 1080p"]);
        let live = vec![item(&f.id, "Show S01E03 1080p", "magnet:Show S01E03 1080p")];
        assert!(follow_scan_poll(&store, &f, &live).is_empty());
        assert!(!store.load_series().unwrap()[0].backfill);
        assert!(second_scan_items(&store, &f).is_empty());
    }
    // Dead link: offered once in the scan (its fetch then fails and is
    // dropped/logged by the worker); flag off, no second scan.
    {
        let s = flagged_show();
        let (_d, store) = store_with(&s, &f, &[]);
        let mut dead = entry("Show S01E03 1080p");
        dead.link = "https://dead.example/x.torrent".to_owned();
        dead.key = dead.link.clone();
        store.save_entry_cache(&f.id, &[dead]).unwrap();
        let extra = follow_scan_poll(&store, &f, &[]);
        assert_eq!(extra.len(), 1);
        assert!(!extra[0].link.starts_with("magnet:"));
        assert!(!store.load_series().unwrap()[0].backfill);
        assert!(second_scan_items(&store, &f).is_empty());
    }
    // Owner is another show: this show was scanned, flag off anyway.
    {
        let mut other = Series::new("s2", "Zebra");
        downloaded(&mut other, Some(1), 1, "o1");
        let (_d, store) = store_with(&flagged_show(), &f, &["Zebra S01E01 1080p"]);
        store.upsert_series(&other).unwrap();
        assert!(follow_scan_poll(&store, &f, &[]).is_empty());
        let loaded = store.load_series().unwrap();
        assert!(!loaded.iter().find(|s| s.id == "s1").unwrap().backfill);
        assert!(second_scan_items(&store, &f).is_empty());
    }
}

#[test]
fn removed_episode_cached_better_release_not_taken_on_later_poll() {
    // S01E03's torrent was removed unfinished (history mark, entry still
    // tracked at the removed job). The cached 1080p release over the
    // tracked 720p entry must not be fetched again on a later poll:
    // after the one follow scan the flag is off on disk.
    let f = feed("https://example.com/rss");
    let mut s = flagged_show();
    s.episodes.get_mut("S01E01").unwrap().resolution = "720p".to_owned();
    downloaded(&mut s, Some(1), 3, "oldjob");
    s.episodes.get_mut("S01E03").unwrap().resolution = "720p".to_owned();
    s.episodes.get_mut("S01E03").unwrap().quality_rank = 0;
    let (_d, store) = store_with(&s, &f, &["Show S01E03 1080p"]);
    let mut rec = record(&["S01E03"]);
    rec.job_id = "oldjob".to_owned();
    rec.removed_incomplete = true;
    store
        .transact_episode_history(|h| {
            h.records.push(rec);
            true
        })
        .unwrap();
    // Poll 1 (follow scan): item offered once.
    let extra = follow_scan_poll(&store, &f, &[]);
    assert_eq!(extra.len(), 1);
    let reloaded = store.load_series().unwrap();
    assert!(!reloaded[0].backfill, "flag off on disk after one scan");
    assert_eq!(reloaded[0].episodes["S01E03"].job_id, "oldjob");
    // Later poll: no scan, so the cached better release is never taken.
    assert!(second_scan_items(&store, &f).is_empty());
    let reloaded2 = store.load_series().unwrap();
    assert_eq!(reloaded2[0].episodes["S01E03"].job_id, "oldjob");
    assert!(!reloaded2[0].episodes["S01E03"].upgraded);
}

#[test]
fn satisfied_second_key_persisted_on_existing_history_row() {
    // Same show and job already has a row: a Satisfied/second-episode
    // record adds its keys to that row on disk; nothing else changes.
    let dir = fresh_dir("satisfied-history");
    let store = Store::open(&dir).unwrap();
    let mut first = record(&["S01E03"]);
    first.job_id = "jobx".to_owned();
    first.release_title = "Show S01E03 1080p".to_owned();
    first.group = "GroupA".to_owned();
    first.resolution = "1080p".to_owned();
    pixeltorrent::commands::apply_poll_episode_history(&store, &[first.clone()], &[]).unwrap();
    let mut second = record(&["S01E04", "S01E03"]);
    second.job_id = "jobx".to_owned();
    second.release_title = "Different Title".to_owned();
    second.group = "GroupB".to_owned();
    second.resolution = "720p".to_owned();
    pixeltorrent::commands::apply_poll_episode_history(&store, &[second], &[]).unwrap();
    let loaded = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        _ => panic!("history should load"),
    };
    assert_eq!(loaded.records.len(), 1, "{:?}", loaded.records);
    let row = &loaded.records[0];
    assert_eq!(
        row.episode_keys,
        vec!["S01E03".to_owned(), "S01E04".to_owned()]
    );
    assert_eq!(row.release_title, first.release_title);
    assert_eq!(row.group, first.group);
    assert_eq!(row.resolution, first.resolution);
    assert_eq!(row.job_id, "jobx");
}

/// Shows 1, 2 and 5 are there, so 3 and 4 are gaps until torrent `bb` has them.
fn show_with_gap(dir: &std::path::Path) -> (Store, Feed) {
    let store = Store::open(dir).unwrap();
    let f = feed("https://example.com/rss");
    store.save_feeds(std::slice::from_ref(&f)).unwrap();
    let mut s = Series::new("s1", "Show");
    for ep in [1u32, 2, 5] {
        downloaded(&mut s, Some(1), ep, "old");
    }
    store.upsert_series(&s).unwrap();
    (store, f)
}

fn app(dir: &std::path::Path, finishes: bool) -> pixeltorrent::engine::Engine<Fake> {
    let mut backend = Fake::with_torrent(Default::default(), vec![("ep.mkv", 4)]);
    backend.stats.size_bytes = 4;
    backend.stats.downloaded_bytes = if finishes { 4 } else { 1 };
    backend.progress = vec![backend.stats.downloaded_bytes];
    let mut engine = engine_with(dir, backend, 5);
    engine.load_resumes().unwrap();
    engine
}

/// What the feed check does for one accepted release of torrent `bb`.
fn poll_adds(
    engine: &mut pixeltorrent::engine::Engine<Fake>,
    store: &Store,
    f: &Feed,
    title: &str,
    save: &std::path::Path,
) {
    engine
        .add(
            "bb".to_owned(),
            "Show".to_owned(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
    let mut s = store.load_series().unwrap().remove(0);
    let plan = planned(&s, f, title, "magnet:bb");
    assert_eq!(plan.decision.action, JobAction::Add);
    record_episode(&mut s, &plan.decision, "bb", title, "magnet:bb", 100);
    store.upsert_series(&s).unwrap();
    let row = EpisodeRecord::from_match(&s, &plan.decision, "bb", title, 100).unwrap();
    let now = engine.history_snapshot("bb").unwrap();
    let note = pixeltorrent::history::HistoryNote {
        job_id: "bb".to_owned(),
        location: now.content_dir.to_string_lossy().into_owned(),
        files: pixeltorrent::history::video_file_paths(&now.content_dir, &now.files),
        completed_at: now.completed_at,
    };
    pixeltorrent::commands::apply_poll_episode_history(store, &[row], &[note]).unwrap();
}

fn remove_bb(engine: &mut pixeltorrent::engine::Engine<Fake>, store: &Store) {
    let ids = ["bb".to_owned()];
    let report =
        pixeltorrent::commands::remove_jobs_with_history(engine, store, &ids, false).unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
}

fn rows(store: &Store) -> Vec<EpisodeRecord> {
    match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h.records,
        _ => panic!("history should load"),
    }
}

fn row<'a>(rows: &'a [EpisodeRecord], key: &str) -> &'a EpisodeRecord {
    let mut with_key = rows
        .iter()
        .filter(|r| r.episode_keys.iter().any(|k| k == key));
    let found = with_key.next().expect("a row");
    assert!(with_key.next().is_none(), "{key} is in two rows: {rows:?}");
    found
}

/// Keys and states the Episodes dialog lists.
fn listed(store: &Store, jobs: &[JobSnap]) -> Vec<(String, MissingStatus)> {
    let s = store.load_series().unwrap().remove(0);
    let result = compute_missing_with_jobs(&s, &[], &[], &rows(store), jobs);
    episodes(&result)
        .iter()
        .map(|e| (e.key.clone(), e.status.clone()))
        .collect()
}

/// Episode 3 finished with torrent `bb`, which was then removed.
fn episode_3_finished_and_removed(dir: &std::path::Path) -> (Store, Feed) {
    let (store, f) = show_with_gap(dir);
    let mut engine = app(dir, true);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E03 1080p",
        &dir.join("one"),
    );
    engine.tick_elapsed(1);
    remove_bb(&mut engine, &store);
    let rows = rows(&store);
    assert!(row(&rows, "S01E03").completed_at.is_some());
    (store, f)
}

#[test]
fn an_episode_of_a_second_attempt_is_missing_when_that_attempt_is_removed() {
    let dir = fresh_dir("second-attempt-removed");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("one"),
    );
    assert!(row(&rows(&store), "S01E04").completed_at.is_none());
    remove_bb(&mut engine, &store);
    assert_eq!(
        listed(&store, &[]),
        [("S01E04".to_owned(), MissingStatus::Removed)]
    );
    assert!(row(&rows(&store), "S01E03").completed_at.is_some());
}

#[test]
fn a_failed_second_attempt_leaves_the_finished_episode_alone() {
    let dir = fresh_dir("second-attempt-failed");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("one"),
    );
    assert_eq!(
        listed(&store, &[snap("bb", JobSnapState::Error, Some("boom"))]),
        [("S01E04".to_owned(), MissingStatus::Failed)]
    );
}

#[test]
fn a_second_attempt_that_finishes_counts_from_its_own_finish() {
    let dir = fresh_dir("second-attempt-done");
    let (store, f) = episode_3_finished_and_removed(&dir);
    store
        .transact_episode_history(|h| {
            h.records[0].completed_at = Some(7);
            true
        })
        .unwrap();
    let mut engine = app(&dir, true);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("two"),
    );
    engine.tick_elapsed(1);
    pixeltorrent::commands::sync_series_history(&engine, &store, "s1").unwrap();
    let after = rows(&store);
    assert_eq!(row(&after, "S01E03").completed_at, Some(7));
    assert!(row(&after, "S01E04").completed_at.is_some_and(|at| at > 7));
    assert_eq!(
        row(&after, "S01E03").location,
        row(&after, "S01E04").location
    );
    remove_bb(&mut engine, &store);
    assert!(listed(&store, &[]).is_empty());
}

#[test]
fn a_second_attempt_survives_a_restart_as_unfinished() {
    let dir = fresh_dir("second-attempt-restart");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("one"),
    );
    engine.save_all().unwrap();
    drop((engine, store));

    let store = Store::open(&dir).unwrap();
    let mut engine = app(&dir, false);
    assert_eq!(engine.jobs().len(), 1);
    pixeltorrent::commands::sync_series_history(&engine, &store, "s1").unwrap();
    assert!(row(&rows(&store), "S01E04").completed_at.is_none());
    remove_bb(&mut engine, &store);
    assert_eq!(
        listed(&store, &[]),
        [("S01E04".to_owned(), MissingStatus::Removed)]
    );
}

#[test]
fn an_unfinished_attempt_elsewhere_does_not_move_the_finished_episode() {
    let dir = fresh_dir("second-attempt-location");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let place = |key: &str| row(&rows(&store), key).location.clone().unwrap();
    let first = place("S01E03");
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("two"),
    );
    assert_eq!(place("S01E03"), first);
    assert_ne!(place("S01E04"), first);

    let moved = |to: &str| {
        let files = ["ep.mkv".to_owned()];
        pixeltorrent::commands::note_job_location_at(&store, "bb", to.as_ref(), &files).unwrap();
    };
    moved("D:/three");
    assert_eq!(place("S01E03"), first);
    assert_eq!(place("S01E04"), "D:/three");
    // In one folder, a move takes both along.
    moved(&first);
    moved("D:/four");
    assert_eq!(place("S01E03"), "D:/four");
    assert_eq!(place("S01E04"), "D:/four");
}

#[test]
fn removing_marks_an_attempt_whose_history_row_was_never_saved() {
    let dir = fresh_dir("second-attempt-unsaved");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("one"),
    );
    store
        .transact_episode_history(|h| {
            h.records.retain(|r| r.completed_at.is_some());
            true
        })
        .unwrap();
    remove_bb(&mut engine, &store);
    assert_eq!(
        listed(&store, &[]),
        [("S01E04".to_owned(), MissingStatus::Removed)]
    );
}

#[test]
fn backups_keep_both_rows_and_seeding_keeps_the_removed_mark() {
    use pixeltorrent::backup;
    let dir = fresh_dir("second-attempt-backup");
    let (store, f) = episode_3_finished_and_removed(&dir);
    let mut engine = app(&dir, false);
    poll_adds(
        &mut engine,
        &store,
        &f,
        "Show S01E04 1080p",
        &dir.join("one"),
    );
    remove_bb(&mut engine, &store);
    let before = rows(&store);

    let json = backup::to_json(&backup::create(&store, 1).unwrap()).unwrap();
    let mut saved = backup::parse(&json).unwrap();
    let other = Store::open(fresh_dir("second-attempt-restored")).unwrap();
    backup::restore(&other, &saved).unwrap();
    assert_eq!(rows(&other), before);

    // An older backup has no history: the shows only add what is not there.
    saved.episode_history = None;
    backup::restore(&store, &saved).unwrap();
    let after = rows(&store);
    assert_eq!(after[..before.len()], before);
    assert_eq!(
        listed(&store, &[]),
        [("S01E04".to_owned(), MissingStatus::Removed)]
    );
}

#[test]
fn history_written_before_the_removed_mark_still_loads() {
    let dir = fresh_dir("old-history");
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("episode_history.json"),
        r#"{"records":[{"series_id":"s1","episode_keys":["S01E03"],"job_id":"bb","completed_at":7}]}"#,
    )
    .unwrap();
    let mut next = record(&["S01E03", "S01E04"]);
    next.job_id = "bb".to_owned();
    pixeltorrent::commands::apply_poll_episode_history(&store, &[next], &[]).unwrap();
    let after = rows(&store);
    assert_eq!(row(&after, "S01E03").completed_at, Some(7));
    assert_eq!(row(&after, "S01E04").completed_at, None);
}

/// Episode 3 in 720p, removed before it finished.
fn episode_3_removed_unfinished(dir: &std::path::Path) -> (Store, Feed) {
    let (store, f) = show_with_gap(dir);
    let mut engine = app(dir, false);
    let title = "Show S01E03 720p";
    poll_adds(&mut engine, &store, &f, title, &dir.join("one"));
    remove_bb(&mut engine, &store);
    (store, f)
}

#[test]
fn skipping_a_removed_episode_shows_it_as_skipped_and_can_be_undone() {
    let dir = fresh_dir("skip-removed");
    let (store, _f) = episode_3_removed_unfinished(&dir);
    let e3 = || {
        let s = store.load_series().unwrap().remove(0);
        let result = compute_missing(&s, &[], &[], &rows(&store));
        let count = result.count();
        let row = episodes(&result)
            .iter()
            .find(|e| e.key == "S01E03")
            .cloned()
            .expect("listed");
        (row.status, row.skip_reason, count)
    };
    assert_eq!(e3(), (MissingStatus::Removed, None, 2));
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    let skipped = Some(SkipReason::UserSkipped);
    assert_eq!(e3(), (MissingStatus::Skipped, skipped, 1));
    set_episode_skipped(&store, "s1", "S01E03", false, &[]).unwrap();
    assert_eq!(e3(), (MissingStatus::Removed, None, 2));
}

#[test]
fn a_skipped_failed_episode_stays_failed_and_carries_the_skip() {
    let mut s = series_with_failed_e3("j3", "Show S01E03 1080p");
    set_skipped(&mut s, "S01E03", true);
    let jobs = [snap("j3", JobSnapState::Error, Some("boom"))];
    let result = compute_missing_with_jobs(&s, &[], &[], &[], &jobs);
    let row = &episodes(&result)[0];
    assert_eq!(row.status, MissingStatus::Failed);
    assert_eq!(row.skip_reason, Some(SkipReason::UserSkipped));
}

#[test]
fn a_skipped_episode_is_never_upgraded_by_a_later_single_release() {
    let dir = fresh_dir("skip-upgrade");
    let (store, f) = episode_3_removed_unfinished(&dir);
    let better = "Show S01E03 1080p";
    let decide = || {
        let s = store.load_series().unwrap().remove(0);
        let decision = planned(&s, &f, better, "magnet:better").decision;
        (decision.action, decision.reason)
    };
    let upgrade = (JobAction::Upgrade, "better-release".to_owned());
    assert_eq!(decide(), upgrade);
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    assert_eq!(decide(), (JobAction::Ignore, "you-skipped".to_owned()));
    // Choosing a release by hand still goes past the skip.
    let s = store.load_series().unwrap().remove(0);
    let request = req("S01E03", &f.id, better, "magnet:better");
    let chosen = plan_explicit_request(&s, &request, 3000, &rows(&store), &[]);
    assert_eq!(chosen.action, JobAction::Add);
    set_episode_skipped(&store, "s1", "S01E03", false, &[]).unwrap();
    assert_eq!(decide(), upgrade);
}

#[test]
fn packs_and_batches_do_not_look_at_skips() {
    let f = feed("https://example.com/rss");
    let mut s = Series::new("s1", "Show");
    let decide = |s: &Series, title: &str| planned(s, &f, title, "magnet:p").decision;
    let pack = "[Group] Show S01 Complete (1080p)";
    set_skipped(&mut s, "S01E03", true);
    assert_eq!(decide(&s, pack).action, JobAction::Add);
    let batch = decide(&s, "Show S01E03-E04 1080p");
    assert_eq!(batch.action, JobAction::Add);
    assert_eq!(batch.keys, ["S01E03", "S01E04"]);
    // Once an episode of the season has a download, no pack of it is taken.
    downloaded(&mut s, Some(1), 3, "gone");
    assert_eq!(decide(&s, pack).reason, "season-covered");
    let batch = decide(&s, "Show S01E03-E04 1080p");
    assert_eq!(batch.action, JobAction::Add);
    assert_eq!(batch.keys, ["S01E04"]);
}

#[test]
fn a_removed_season_pack_has_its_own_row() {
    let f = feed("https://example.com/rss");
    let pack_title = "[Group] Show S01 Complete (1080p)";
    let mut s = Series::new("s1", "Show");
    let decision = planned(&s, &f, pack_title, "magnet:pack").decision;
    record_episode(&mut s, &decision, "pack", pack_title, "magnet:pack", 100);
    let mut rec = record(&[&pack_key(1)]);
    rec.job_id = "pack".to_owned();
    rec.removed_incomplete = true;
    let records = [rec];
    let keys = |s: &Series, titles: &[&str]| {
        let caches = caches(&f, titles);
        let result = compute_missing(s, std::slice::from_ref(&f), &caches, &records);
        episodes(&result)
            .iter()
            .map(|e| (e.key.clone(), e.status.clone()))
            .collect::<Vec<_>>()
    };
    let row = |key: &str, status| (key.to_owned(), status);
    let pack_row = row("S01PACK", MissingStatus::Removed);
    assert_eq!(keys(&s, &[pack_title]), std::slice::from_ref(&pack_row));
    assert_offers_accepted(&s, &f, &[pack_title], &records, &[]);

    // A known single episode is listed itself and stands for the pack.
    let single = [pack_title, "Show S01E05 1080p"];
    assert_eq!(keys(&s, &single), [row("S01E05", MissingStatus::Removed)]);
    // One that was out before the follow says nothing about the pack.
    downloaded(&mut s, Some(1), 5, ALREADY_OUT);
    assert_eq!(keys(&s, &single), [pack_row]);
}

#[test]
fn a_failed_pack_does_not_offer_skip() {
    let mut s = Series::new("s1", "Show");
    for ep in [1, 3] {
        downloaded(&mut s, Some(2), ep, "done");
    }
    let mut rec = record(&[&pack_key(1)]);
    rec.job_id = "pack".to_owned();
    let jobs = [snap("pack", JobSnapState::Error, Some("boom"))];
    let result = compute_missing_with_jobs(&s, &[], &[], &[rec], &jobs);
    let skips: Vec<(&str, bool)> = episodes(&result)
        .iter()
        .map(|e| (e.key.as_str(), e.can_skip()))
        .collect();
    assert_eq!(skips, [("S02E02", true), ("S01PACK", false)]);

    let ui = include_str!("../ui/main.slint").replace("\r\n", "\n");
    assert!(ui.contains(r#"row.is-pack ? "Dismiss" : "Skip""#));
    let button = ui.find("root.missing-toggle-skip(row.key").unwrap();
    let row = &ui[..button];
    let shown_if = row.rfind("if row.can-skip: HorizontalLayout {").unwrap();
    assert!(!row[shown_if..].contains("for "), "Skip follows can-skip");
}

/// Answers each connection with `status`, or hangs up when it is empty.
fn server(status: &'static str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = std::io::Read::read(&mut stream, &mut [0; 2048]);
            if !status.is_empty() {
                let answer =
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = std::io::Write::write_all(&mut stream, answer.as_bytes());
            }
        }
    });
    format!("http://{address}")
}

#[test]
fn only_the_http_status_says_a_release_is_gone() {
    let http = pixeltorrent::rss::RealHttp::new().unwrap();
    let gone = |status: &'static str, path: &str| {
        let url = format!("{}{path}", server(status));
        http.fetch_torrent(&url).unwrap_err().is_permanent()
    };
    let link = "/download/1404123.torrent";
    assert!(!gone("503 Service Unavailable", link));
    assert!(!gone("", link), "no answer at all");
    assert!(!gone(
        "500 Internal Server Error",
        "/invalid/not found.torrent"
    ));
    assert!(gone("404 Not Found", "/download/7.torrent"));
    assert!(gone("410 Gone", "/download/7.torrent"));
    let add_error = "cannot create D:/shows/1404123";
    assert!(!pixeltorrent::missing::failure_is_permanent(add_error));
}

#[test]
fn skipping_cancels_the_queued_download_of_that_episode() {
    let (base, f) = seasonal1234();
    let titles = [
        "Show S01E03 1080p",
        "Show S01E03-E04 1080p",
        "Show S01E05 1080p",
    ];
    let (_dir, store) = store_with(&base, &f, &titles);
    let queue = |title: &str, key: &str| {
        let link = entry(title).key;
        assert!(queue_explicit_download(&store, "s1", &f.id, &link, key, &[]).unwrap());
    };
    let queued = || -> Vec<String> {
        let s = store.load_series().unwrap().remove(0);
        s.explicit_requests.into_iter().map(|r| r.title).collect()
    };
    queue(titles[0], "S01E03");
    queue(titles[2], "S01E05");

    // A check is already running with the request in its copies.
    let running = store.load_series().unwrap();
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    assert_eq!(queued(), [titles[2]], "other episodes stay queued");
    let fake = RefCell::new(FakeAdd::default());
    run_locked_phase(
        &store,
        &running,
        &running,
        &["s1".to_owned()],
        &HashMap::new(),
        &HashMap::new(),
        &[],
        &[],
        &fake,
    )
    .unwrap();
    assert_eq!(fake.borrow().calls, [entry(titles[2]).link]);
    assert!(queued().is_empty());

    // Episode 4 is there already, so this batch would only fetch episode 3.
    queue(titles[1], "S01E03");
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    assert!(queued().is_empty());
}

#[test]
fn a_skip_keeps_a_queued_batch_only_while_it_brings_another_missing_episode() {
    let (base, f) = seasonal1234();
    for title in ["Show S01E03-E05 1080p", "Show S01 Complete 1080p"] {
        let titles = [title, "Show S01E05 1080p"];
        let (_dir, store) = store_with(&base, &f, &titles);
        let link = entry(title).key;
        assert!(queue_explicit_download(&store, "s1", &f.id, &link, "S01E03", &[]).unwrap());
        let row = |key: &str| {
            let s = store.load_series().unwrap().remove(0);
            let caches = caches(&f, &titles);
            let result = compute_missing(&s, std::slice::from_ref(&f), &caches, &[]);
            let row = episodes(&result).iter().find(|e| e.key == key).unwrap();
            let says_so = row.explanation.contains("queued batch still downloads");
            (row.queued_request, says_so)
        };
        assert_eq!(row("S01E03"), (true, false), "{title}");

        set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
        assert_eq!(row("S01E03"), (true, true), "{title} brings episode 5");

        set_episode_skipped(&store, "s1", "S01E05", true, &[]).unwrap();
        assert_eq!(row("S01E03"), (false, false), "{title} brings nothing");
    }
}

/// Episode 4 was removed unfinished; its record says so until it is finished.
fn removed_e4() -> (Series, Feed, EpisodeRecord) {
    let (mut s, f) = seasonal1234();
    downloaded(&mut s, Some(1), 4, "job4");
    let mut rec = record(&["S01E04"]);
    rec.job_id = "job4".to_owned();
    rec.removed_incomplete = true;
    (s, f, rec)
}

fn save_history(store: &Store, records: &[EpisodeRecord]) {
    let saved = store.transact_episode_history(|history| {
        history.records = records.to_vec();
        true
    });
    assert!(saved.unwrap());
}

#[test]
fn a_skip_drops_a_batch_whose_other_episode_was_brought_back() {
    let batch = "Show S01E03-E04 1080p";
    let live = [snap("job4", JobSnapState::Active, None)];
    let (s, f, rec) = removed_e4();
    for located_first in [true, false] {
        let (_dir, store) = store_with(&s, &f, &[batch]);
        save_history(&store, std::slice::from_ref(&rec));
        let link = entry(batch).key;
        let queue = |jobs: &[JobSnap]| {
            queue_explicit_download(&store, "s1", &f.id, &link, "S01E03", jobs).unwrap()
        };
        let queued = || store.load_series().unwrap()[0].explicit_requests.len();
        assert!(queue(&[]));
        let jobs = if located_first { &live[..] } else { &[] };
        set_episode_skipped(&store, "s1", "S01E03", true, jobs).unwrap();
        // Still gone at the skip, the batch waits for it, also over a poll.
        assert_eq!(queued(), usize::from(!located_first));
        let mut shows = store.load_series().unwrap();
        assert!(drop_unneeded_batches(&store, &mut shows, &[]).is_empty());
        if located_first {
            continue;
        }

        // Brought back before the poll gets to the batch.
        assert_eq!(drop_unneeded_batches(&store, &mut shows, &live), [0]);
        assert!(shows[0].explicit_requests.is_empty());

        // Chosen again, or no longer skipped: it is wanted for episode 3.
        assert!(queue(&live), "not only \"already queued\"");
        let mut shows = store.load_series().unwrap();
        assert!(drop_unneeded_batches(&store, &mut shows, &live).is_empty());
        set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
        set_episode_skipped(&store, "s1", "S01E03", false, &[]).unwrap();
        let mut shows = store.load_series().unwrap();
        assert!(drop_unneeded_batches(&store, &mut shows, &live).is_empty());
        assert_eq!(queued(), 1);
    }
}

#[test]
fn a_skip_keeps_a_batch_while_the_history_cannot_be_read() {
    let (base, f) = seasonal1234();
    let batch = "Show S01E03-E05 1080p";
    let (dir, store) = store_with(&base, &f, &[batch, "Show S01E05 1080p"]);
    let link = entry(batch).key;
    queue_explicit_download(&store, "s1", &f.id, &link, "S01E03", &[]).unwrap();
    // A folder there cannot be read as a file.
    std::fs::create_dir_all(dir.join("episode_history.json")).unwrap();
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    let mut shows = store.load_series().unwrap();
    assert_eq!(shows[0].explicit_requests.len(), 1);

    std::fs::remove_dir(dir.join("episode_history.json")).unwrap();
    assert!(drop_unneeded_batches(&store, &mut shows, &[]).is_empty());
    shows[0].skipped_episodes.push("S01E05".to_owned());
    assert_eq!(drop_unneeded_batches(&store, &mut shows, &[]), [0]);
}

#[test]
fn a_skip_leaves_a_batch_chosen_for_another_episode_queued() {
    let (base, f) = seasonal1234();
    let batch = "Show S01E03-E05 1080p";
    let (_dir, store) = store_with(&base, &f, &[batch]);
    let link = entry(batch).key;
    queue_explicit_download(&store, "s1", &f.id, &link, "S01E05", &[]).unwrap();
    set_episode_skipped(&store, "s1", "S01E03", true, &[]).unwrap();
    let s = store.load_series().unwrap().remove(0);
    assert_eq!(s.explicit_requests.len(), 1);
}

#[test]
fn a_batch_chosen_after_a_removed_pack_records_all_its_episodes() {
    let f = feed("https://example.com/rss");
    let (pack, batch) = ("Show S01 Complete 1080p", "Show S01E05-E06 1080p");
    let mut s = Series::new("s1", "Show");
    let decision = planned(&s, &f, pack, "magnet:pack").decision;
    record_episode(&mut s, &decision, "pack", pack, "magnet:pack", 100);
    let mut rec = record(&[&pack_key(1)]);
    rec.job_id = "pack".to_owned();
    rec.removed_incomplete = true;
    let records = [rec];
    let request = req("S01E05", &f.id, batch, "magnet:batch");

    let decision = plan_explicit_request(&s, &request, 200, &records, &[]);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, ["S01E05", "S01E06"]);
    record_episode(&mut s, &decision, "batch", batch, "magnet:batch", 200);
    let jobs = [snap("batch", JobSnapState::Active, None)];
    let caches = caches(&f, &[batch]);
    let feeds = std::slice::from_ref(&f);
    let result = compute_missing_with_jobs(&s, feeds, &caches, &records, &jobs);
    let keys: Vec<&str> = episodes(&result).iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["S01PACK"], "both episodes are on their way");

    // While the pack itself is fine, it still covers the other episode.
    let mut s = Series::new("s1", "Show");
    downloaded(&mut s, Some(1), 5, "single");
    let state = s.episodes["S01E05"].clone();
    s.episodes.insert(
        pack_key(1),
        EpisodeState {
            job_id: "pack".to_owned(),
            ..state
        },
    );
    let mut rec = record(&["S01E05"]);
    rec.job_id = "single".to_owned();
    rec.removed_incomplete = true;
    let jobs = [snap("pack", JobSnapState::Active, None)];
    let decision = plan_explicit_request(&s, &request, 200, &[rec], &jobs);
    assert_eq!(decision.keys, ["S01E05"]);
}

#[test]
fn a_batch_for_a_failed_episode_leaves_the_record_of_a_complete_one() {
    let f = feed("https://example.com/rss");
    let batch = "Show S01E03-E07 1080p";
    let mut s = Series::new("s1", "Show");
    for ep in 3..=6 {
        downloaded(&mut s, Some(1), ep, &format!("job{ep}"));
    }
    let mut complete = record(&["S01E04"]);
    complete.job_id = "job4".to_owned();
    complete.completed_at = Some(50);
    // Known from the history only.
    let mut old = record(&["S01E07"]);
    old.completed_at = Some(40);
    let mut removed = record(&["S01E06"]);
    removed.job_id = "job6".to_owned();
    removed.removed_incomplete = true;
    let jobs = [
        snap("job3", JobSnapState::Error, Some("boom")),
        snap("job4", JobSnapState::Done, None),
        snap("job5", JobSnapState::Active, None),
    ];
    let request = req("S01E03", &f.id, batch, "magnet:batch");
    let decision = plan_explicit_request(&s, &request, 200, &[complete, old, removed], &jobs);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, ["S01E03", "S01E06"], "only what is not here");
    assert_eq!(decision.episodes, [(Some(1), 3), (Some(1), 6)]);
    record_episode(&mut s, &decision, "batch", batch, "magnet:batch", 200);
    let jobs: Vec<&str> = s.episodes.values().map(|e| e.job_id.as_str()).collect();
    assert_eq!(jobs, ["batch", "job4", "job5", "batch"]);
}

#[test]
fn queueing_a_pack_brings_its_dismissed_row_back() {
    let f = feed("https://example.com/rss");
    let (pack, single) = ("Show S01 Complete 1080p", "Show S01E05 1080p");
    let mut s = Series::new("s1", "Show");
    set_skipped(&mut s, "S01PACK", true);
    set_skipped(&mut s, "S02PACK", true);
    let (_dir, store) = store_with(&s, &f, &[pack, single]);
    let skips = || store.load_series().unwrap().remove(0).skipped_episodes;
    let queue = |title: &str, key: &str| {
        queue_explicit_download(&store, "s1", &f.id, &entry(title).key, key, &[]).unwrap()
    };

    assert!(queue(single, "S01E05"));
    assert_eq!(skips(), ["S01PACK", "S02PACK"], "a single is not the pack");
    for key in ["S01E05", "S01PACK"] {
        set_episode_skipped(&store, "s1", "S01PACK", true, &[]).unwrap();
        assert!(queue(pack, key));
        assert_eq!(skips(), ["S02PACK"], "chosen on {key}");
    }

    let mut s = store.load_series().unwrap().remove(0);
    for r in &mut s.explicit_requests {
        r.state = ExplicitState::Failed("boom".to_owned());
    }
    set_skipped(&mut s, "S01PACK", true);
    store.upsert_series(&s).unwrap();
    assert!(retry_explicit_request(&store, "s1", "S01PACK").unwrap());
    assert_eq!(skips(), ["S02PACK"], "Try again queues it as well");
}

#[test]
fn a_removed_pack_stays_listed_until_a_counted_row_stands_for_its_season() {
    let f = feed("https://example.com/rss");
    let pack_title = "[Group] Show S01 Complete (1080p)";
    let mut s = Series::new("s1", "Show");
    let decision = planned(&s, &f, pack_title, "magnet:pack").decision;
    record_episode(&mut s, &decision, "pack", pack_title, "magnet:pack", 100);
    let mut rec = record(&[&pack_key(1)]);
    rec.job_id = "pack".to_owned();
    rec.removed_incomplete = true;
    let mut records = vec![rec];
    let listed = |s: &Series, records: &[EpisodeRecord], titles: &[&str]| {
        let caches = caches(&f, titles);
        let result = compute_missing(s, std::slice::from_ref(&f), &caches, records);
        let keys: Vec<String> = episodes(&result).iter().map(|e| e.key.clone()).collect();
        (keys.join(" "), result.count())
    };
    let titles = [pack_title, "Show S01E05 1080p"];

    let mut skipped = s.clone();
    set_skipped(&mut skipped, "S01E05", true);
    let both = ("S01E05 S01PACK".to_owned(), 1);
    assert_eq!(listed(&skipped, &records, &titles), both);

    downloaded(&mut s, Some(1), 5, "single");
    let pack = ("S01PACK".to_owned(), 1);
    assert_eq!(listed(&s, &records, &titles), pack);

    // The user removed this season, so nothing of it comes back by itself,
    // but the row offers the single episode as well as the pack.
    let titles = [pack_title, "Show S01E05 1080p", "Show S01E06 1080p"];
    let automatic = planned(&s, &f, titles[2], "magnet:six").decision;
    assert_eq!(automatic.reason, "covered-by-pack");
    let six = ("S01E06".to_owned(), 1);
    assert_eq!(listed(&s, &records, &titles), six);
    assert_offers_accepted(&s, &f, &titles, &records, &[]);

    records[0].completed_at = Some(200);
    assert_eq!(listed(&s, &records, &titles), (String::new(), 0));
}

#[test]
fn pack_rows_are_listed_in_season_order() {
    let s = Series::new("s1", "Show");
    let packs = |removed: bool| -> Vec<EpisodeRecord> {
        (1..=9)
            .map(|season| {
                let mut rec = record(&[&pack_key(season)]);
                rec.job_id = format!("pack{season}");
                rec.removed_incomplete = removed;
                rec
            })
            .collect()
    };
    let failed: Vec<JobSnap> = (1..=9)
        .map(|n| snap(&format!("pack{n}"), JobSnapState::Error, Some("boom")))
        .collect();
    let expected: Vec<String> = (1..=9).map(pack_key).collect();
    for (records, jobs) in [(packs(true), Vec::new()), (packs(false), failed)] {
        let result = compute_missing_with_jobs(&s, &[], &[], &records, &jobs);
        let keys: Vec<&str> = episodes(&result).iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, expected);
    }
}

#[test]
fn a_removed_pack_can_be_dismissed_and_brought_back() {
    let f = feed("https://example.com/rss");
    let mut rec = record(&[&pack_key(1)]);
    rec.job_id = "pack".to_owned();
    rec.removed_incomplete = true;
    let records = [rec];
    let (_dir, store) = store_with(&Series::new("s1", "Show"), &f, &[]);
    let row = || {
        let s = store.load_series().unwrap().remove(0);
        let result = compute_missing(&s, &[], &[], &records);
        let row = &episodes(&result)[0];
        assert_eq!(row.key, "S01PACK");
        (row.status.clone(), row.can_skip(), result.count())
    };
    assert_eq!(row(), (MissingStatus::Removed, true, 1));
    set_episode_skipped(&store, "s1", "S01PACK", true, &[]).unwrap();
    assert_eq!(row(), (MissingStatus::Skipped, true, 0));
    let s = store.load_series().unwrap().remove(0);
    let single = planned(&s, &f, "Show S01E05 1080p", "magnet:five").decision;
    assert_eq!(single.action, JobAction::Add, "{}", single.reason);
    set_episode_skipped(&store, "s1", "S01PACK", false, &[]).unwrap();
    assert_eq!(row(), (MissingStatus::Removed, true, 1));
}

/// An episode whose own earlier download was removed, while a batch that holds
/// it is still running, is on its way and not "Removed before it finished".
#[test]
fn an_episode_of_a_running_batch_is_not_listed_as_removed() {
    let s = series_with_failed_e3("gonejob", "Show S01E03 1080p");
    let f = feed("https://example.com/rss");
    let mut gone = record(&["S01E03"]);
    gone.job_id = "gonejob".to_owned();
    gone.removed_incomplete = true;
    let mut batch = record(&["S01E01", "S01E02", "S01E03", "S01E04"]);
    batch.job_id = "batch".to_owned();
    let jobs = [JobSnap {
        id: "batch".to_owned(),
        state: JobSnapState::Active,
        error: None,
    }];
    let result = compute_missing_with_jobs(
        &s,
        std::slice::from_ref(&f),
        &caches(&f, &["Show S01E03 720p"]),
        &[gone, batch],
        &jobs,
    );
    assert!(episodes(&result).is_empty(), "{result:?}");
}
