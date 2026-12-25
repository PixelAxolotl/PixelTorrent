mod common;

use common::{engine_with, fresh_dir, make_torrent, pattern, Fake};
use pixeltorrent::automation::Automation;
use pixeltorrent::autorun;
use pixeltorrent::backup;
use pixeltorrent::commands::{self, LocationMode};
use pixeltorrent::engine::{JobState, TorrentStats};
use pixeltorrent::following;
use pixeltorrent::history::{EpisodeHistory, EpisodeRecord, Presence};
use pixeltorrent::release;
use pixeltorrent::series::{CandidateMatch, EpisodeState, JobAction, Series};
use pixeltorrent::store::Store;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn store_in(tag: &str) -> (PathBuf, Store) {
    let dir = fresh_dir(tag);
    let store = Store::open(&dir).unwrap();
    (dir, store)
}

fn load_history(store: &Store) -> EpisodeHistory {
    use pixeltorrent::store::EpisodeHistoryEntry;
    match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        EpisodeHistoryEntry::Missing => EpisodeHistory::default(),
        EpisodeHistoryEntry::Unreadable(e) => panic!("history unreadable: {e}"),
    }
}

fn save_history(store: &Store, history: &EpisodeHistory) {
    store
        .transact_episode_history(|current| {
            *current = history.clone();
            true
        })
        .unwrap();
}

fn series_with_episodes() -> Series {
    let mut s = Series::new("s1", "Show");
    let ep = |job_id: &str, title: &str, added_at: u64| EpisodeState {
        job_id: job_id.to_owned(),
        title: title.to_owned(),
        quality_rank: 1,
        resolution: "1080p".to_owned(),
        group: "Group".to_owned(),
        video_codec: "HEVC".to_owned(),
        added_at,
        ..Default::default()
    };
    s.episodes
        .insert("S01E01".into(), ep("job1", "Show S01E01 1080p", 100));
    s.episodes
        .insert("S01E02".into(), ep("job1", "Show S01E01 1080p", 100));
    s.episodes
        .insert("S01E03".into(), ep("already-out", "Show S01E03", 90));
    let mut held = ep("", "Show S01E04 1080p", 95);
    held.held_title = Some("Show S01E04 1080p".into());
    held.held_link = Some("https://example.invalid/x.torrent".into());
    held.pending_upgrade_until = Some(9999);
    s.episodes.insert("S01E04".into(), held);
    let mut upgraded = ep("job2", "Show S01E05 2160p", 200);
    upgraded.upgraded = true;
    upgraded.resolution = "2160p".into();
    s.episodes.insert("S01E05".into(), upgraded);
    s
}

fn record(job_id: &str, keys: &[&str], added_at: u64) -> EpisodeRecord {
    EpisodeRecord {
        series_id: "s1".to_owned(),
        series_title: "Show".to_owned(),
        episode_keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        job_id: job_id.to_owned(),
        release_title: "Show S01E01 1080p HEVC [Group]".to_owned(),
        group: "Group".to_owned(),
        resolution: "1080p".to_owned(),
        quality_rank: 1,
        video_codec: "HEVC".to_owned(),
        added_at,
        completed_at: None,
        location: None,
        library_files: Vec::new(),
        video_files: None,
        upgraded: false,
        removed_incomplete: false,
    }
}

fn batch_match(action: JobAction) -> CandidateMatch {
    let title = "Show S01E01-E02 1080p HEVC [Group]";
    CandidateMatch {
        keys: vec!["S01E01".into(), "S01E02".into()],
        episodes: vec![(Some(1), 1), (Some(1), 2)],
        parsed: release::parse(title),
        action,
        reason: "new-episode".into(),
    }
}

#[test]
fn round_trip_through_store() {
    let (_dir, store) = store_in("roundtrip");
    let mut history = EpisodeHistory::default();
    assert!(history.record_download(record("job1", &["S01E01", "S01E02"], 100)));
    assert!(history.mark_completed(
        "job1",
        Some(150),
        Some("/downloads/Show"),
        Some(&["/downloads/Show/ep1.mkv".to_owned()])
    ));
    save_history(&store, &history);
    let loaded = load_history(&store);
    assert_eq!(loaded, history);
    assert_eq!(loaded.records[0].completed_at, Some(150));
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some("/downloads/Show")
    );
    assert!(loaded.covers("s1", "S01E02"));
    assert!(!loaded.covers("s1", "S01E09"));
}

#[test]
fn seeding_groups_shared_jobs_and_skips_non_downloads() {
    let series = series_with_episodes();
    let mut history = EpisodeHistory::default();
    assert!(history.seed_from_series(std::slice::from_ref(&series)));
    assert_eq!(history.records.len(), 2, "{history:?}");
    let batch = history.records.iter().find(|r| r.job_id == "job1").unwrap();
    assert_eq!(batch.episode_keys, vec!["S01E01", "S01E02"]);
    assert_eq!(batch.series_title, "Show");
    assert_eq!(batch.group, "Group");
    assert_eq!(batch.resolution, "1080p");
    assert_eq!(batch.added_at, 100);
    assert!(!batch.upgraded);
    let upgraded = history.records.iter().find(|r| r.job_id == "job2").unwrap();
    assert!(upgraded.upgraded);
    assert_eq!(upgraded.episode_keys, vec!["S01E05"]);
    assert!(!history.seed_from_series(std::slice::from_ref(&series)));
    assert_eq!(history.records.len(), 2);
}

#[test]
fn seed_if_missing_only_when_file_missing() {
    let (_dir, store) = store_in("seedload");
    let series = vec![series_with_episodes()];
    let (seeded, warning) = EpisodeHistory::seed_if_missing(&store, &series).unwrap();
    assert!(seeded);
    assert!(warning.is_none());
    assert_eq!(load_history(&store).records.len(), 2);
    let (again, warning) = EpisodeHistory::seed_if_missing(&store, &[]).unwrap();
    assert!(!again);
    assert!(warning.is_none());
}

#[test]
fn upgrade_keeps_both_and_no_duplicates() {
    let series = Series::new("s1", "Show");
    let mut history = EpisodeHistory::default();
    let rec = EpisodeRecord::from_match(
        &series,
        &batch_match(JobAction::Add),
        "job1",
        "Show S01E01-E02 1080p HEVC [Group]",
        100,
    )
    .unwrap();
    assert_eq!(rec.episode_keys, vec!["S01E01", "S01E02"]);
    assert_eq!(rec.resolution, "1080p");
    assert!(history.record_download(rec.clone()));
    assert!(!history.record_download(rec));
    assert_eq!(history.records.len(), 1);
    let up = EpisodeRecord::from_match(
        &series,
        &batch_match(JobAction::Upgrade),
        "job2",
        "Show S01E01-E02 1080p HEVC [Group]",
        200,
    )
    .unwrap();
    assert!(up.upgraded);
    assert!(history.record_download(up));
    assert_eq!(history.records.len(), 2, "upgrade keeps the older record");
    assert!(
        EpisodeRecord::from_match(&series, &batch_match(JobAction::Hold), "job3", "t", 300)
            .is_none()
    );
    assert!(
        EpisodeRecord::from_match(&series, &batch_match(JobAction::Add), "", "t", 300).is_none()
    );
    assert!(EpisodeRecord::from_match(
        &series,
        &batch_match(JobAction::Add),
        following::ALREADY_OUT,
        "t",
        300
    )
    .is_none());
    let mine = history.for_series("s1");
    assert_eq!(mine[0].job_id, "job2");
    assert_eq!(mine[1].job_id, "job1");
}

#[test]
fn pack_key_is_kept_as_cover() {
    let series = Series::new("s1", "Show");
    let mut m = batch_match(JobAction::Add);
    m.keys = vec!["S01PACK".into()];
    m.episodes = vec![(Some(1), 0)]; // season-only marker; from_match only uses keys
    let rec = EpisodeRecord::from_match(&series, &m, "jobp", "Show S01 complete", 100).unwrap();
    assert_eq!(rec.episode_keys, vec!["S01PACK"]);
}

#[test]
fn presence_outcomes() {
    let dir = fresh_dir("presence");
    let f1 = dir.join("ep1.mkv");
    let f2 = dir.join("ep2.mkv");
    std::fs::write(&f1, b"a").unwrap();
    std::fs::write(&f2, b"b").unwrap();
    let mut rec = record("job1", &["S01E01"], 100);
    rec.completed_at = Some(150);
    rec.location = Some(dir.to_string_lossy().into_owned());
    rec.video_files = Some(vec![
        f1.to_string_lossy().into_owned(),
        f2.to_string_lossy().into_owned(),
    ]);
    assert_eq!(rec.presence(), Presence::Found);
    std::fs::remove_file(&f2).unwrap();
    assert_eq!(
        rec.presence(),
        Presence::PartiallyFound,
        "partly deleted batch"
    );
    std::fs::remove_file(&f1).unwrap();
    assert_eq!(rec.presence(), Presence::NotFound);
    let mut never = record("job2", &["S01E02"], 100);
    never.location = Some(dir.to_string_lossy().into_owned());
    assert_eq!(never.presence(), Presence::Unknown, "never completed");
    let mut no_location = record("job3", &["S01E03"], 100);
    no_location.completed_at = Some(150);
    assert_eq!(
        no_location.presence(),
        Presence::Unknown,
        "no location recorded"
    );
    // An existing folder alone is not evidence this job's file is there:
    // a shared download root would look identical. Without known video
    // files the answer is Unknown, whether the folder exists or not.
    let mut folder_only = record("job4", &["S01E04"], 100);
    folder_only.completed_at = Some(150);
    folder_only.location = Some(dir.to_string_lossy().into_owned());
    assert_eq!(folder_only.presence(), Presence::Unknown);
    let mut gone_folder = folder_only.clone();
    gone_folder.location = Some(dir.join("missing").to_string_lossy().into_owned());
    assert_eq!(gone_folder.presence(), Presence::Unknown);
}

#[test]
fn note_completion_writes_only_on_change() {
    let (_dir, store) = store_in("notechange");
    let mut history = EpisodeHistory::default();
    history.record_download(record("job1", &["S01E01"], 100));
    save_history(&store, &history);
    assert!(EpisodeHistory::note_completion(&store, "job1", Some(150), Some("/dl"), None).unwrap());
    assert!(
        !EpisodeHistory::note_completion(&store, "job1", Some(150), Some("/dl"), None).unwrap(),
        "identical update writes nothing"
    );
    let loaded = load_history(&store);
    assert_eq!(loaded.records[0].completed_at, Some(150));
}

#[test]
fn record_survives_job_removal_and_unfollow() {
    let (dir, store) = store_in("survive");
    let series = series_with_episodes();
    store.save_series(std::slice::from_ref(&series)).unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    let backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    // The real pre-removal path the UI uses, not a manual pre-save.
    let outcome =
        commands::note_locations_before_removal(&engine, &store, &["aa".to_owned()]).unwrap();
    assert_eq!(outcome, commands::PreRemovalHistory::Noted);
    let after_note = load_history(&store);
    assert!(
        after_note.records[0].location.is_some(),
        "location captured before removal"
    );
    commands::remove_job(&mut engine, "aa", false).unwrap();
    following::unfollow(&store, "s1").unwrap();
    let loaded = load_history(&store);
    assert_eq!(loaded.records.len(), 1);
    assert_eq!(loaded.records[0].job_id, "aa");
    assert_eq!(loaded.for_series("s1").len(), 1);
}

#[test]
fn location_follows_set_location_move() {
    let dir = fresh_dir("histmove");
    let old_root = dir.join("old");
    let new_root = dir.join("new");
    let old_content = old_root.join("Show");
    let new_content = new_root.join("Show");
    std::fs::create_dir_all(&old_content).unwrap();
    let data = pattern(16384, 3);
    std::fs::write(old_content.join("f0.mkv"), &data).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&old_content))));
    let backend = Fake::with_torrent(torrent, vec![("f0.mkv", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    assert!(EpisodeHistory::note_completion(
        &store,
        "aa",
        Some(120),
        Some(old_content.to_string_lossy().as_ref()),
        Some(&[old_content.join("f0.mkv").to_string_lossy().into_owned()])
    )
    .unwrap());
    let engine = Mutex::new({
        let mut e = engine_with(&dir, backend, 5);
        e.add_import(
            "aa".into(),
            "Show".into(),
            old_root.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            false,
        )
        .unwrap();
        e
    });
    common::set_location(
        &engine,
        &store,
        "aa",
        &new_root.to_string_lossy(),
        LocationMode::Move,
    )
    .unwrap();
    let loaded = load_history(&store);
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(new_content.to_string_lossy().as_ref())
    );
    assert_eq!(
        loaded.records[0].video_files,
        Some(vec![new_content
            .join("f0.mkv")
            .to_string_lossy()
            .into_owned()])
    );
    assert_eq!(loaded.records[0].presence(), Presence::Found);
}

fn finished_backend() -> Fake {
    let mut backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 100)]);
    backend.stats = TorrentStats {
        size_bytes: 100,
        downloaded_bytes: 100,
        ..Default::default()
    };
    backend
}

#[test]
fn sync_gives_already_complete_job_location_and_time() {
    let (dir, store) = store_in("syncdone");
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    let mut engine = engine_with(&dir, finished_backend(), 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    engine.tick_elapsed(1);
    assert_eq!(
        engine
            .jobs()
            .into_iter()
            .find(|j| j.id == "aa")
            .unwrap()
            .state,
        JobState::Done
    );
    let content = engine.content_dir("aa");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("ep.mkv"), b"x").unwrap();
    commands::sync_series_history(&engine, &store, "s1").unwrap();
    let loaded = load_history(&store);
    assert!(loaded.records[0].completed_at.is_some());
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(content.to_string_lossy().as_ref())
    );
    assert_eq!(loaded.records[0].presence(), Presence::Found);
}

#[test]
fn completion_hook_records_time_and_location() {
    let (dir, store) = store_in("autorunhist");
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    let engine = Mutex::new({
        let mut e = engine_with(&dir, finished_backend(), 5);
        e.add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
        e
    });
    {
        let mut e = engine.lock().unwrap();
        let content = e.content_dir("aa");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(content.join("ep.mkv"), b"x").unwrap();
        e.tick_elapsed(1);
    }
    let notes = autorun::handle_completions(&engine, &store, &Automation::default());
    assert!(notes.is_empty(), "{notes:?}");
    let loaded = load_history(&store);
    assert!(loaded.records[0].completed_at.is_some());
    assert!(loaded.records[0].location.is_some());
    assert_eq!(loaded.records[0].presence(), Presence::Found);
}

#[test]
fn backup_round_trip_and_older_backup_without_history() {
    let (_dir, store) = store_in("backuphist");
    let series = series_with_episodes();
    store.save_series(std::slice::from_ref(&series)).unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("job9", &["S01E09"], 300));
    save_history(&store, &history);
    let created = backup::create(&store, 1000).unwrap();
    assert!(created.episode_history.is_some());
    let json = backup::to_json(&created).unwrap();
    let parsed = backup::parse(&json).unwrap();
    let (_dir2, store2) = store_in("backuprestore");
    let summary = backup::restore(&store2, &parsed).unwrap();
    assert!(
        summary.to_string().contains("history replaced"),
        "{summary}"
    );
    assert_eq!(load_history(&store2), history);
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value.as_object_mut().unwrap().remove("episode_history");
    let old = backup::parse(&serde_json::to_string(&value).unwrap()).unwrap();
    assert!(old.episode_history.is_none());
    let (_dir3, store3) = store_in("backupold");
    let mut junk = EpisodeHistory::default();
    junk.record_download(record("junk", &["S99E99"], 1));
    save_history(&store3, &junk);
    // A backup without history keeps the current records and only adds
    // seeded ones that are not already present; its confirmation says so.
    let summary = backup::restore(&store3, &old).unwrap();
    assert!(summary.to_string().contains("history kept"), "{summary}");
    let seeded = load_history(&store3);
    assert_eq!(seeded.records.len(), 3, "{seeded:?}");
    assert!(seeded.records.iter().any(|r| r.job_id == "job1"));
    assert!(seeded.records.iter().any(|r| r.job_id == "job2"));
    assert!(
        seeded.records.iter().any(|r| r.job_id == "junk"),
        "current history is kept: {seeded:?}"
    );
}

#[test]
fn rows_are_newest_first_with_presence() {
    let (dir, store) = store_in("rows");
    let mut history = EpisodeHistory::default();
    let mut r1 = record("job1", &["S01E01"], 100);
    r1.completed_at = Some(150);
    r1.location = Some(dir.to_string_lossy().into_owned());
    let f = dir.join("ep.mkv");
    std::fs::write(&f, b"x").unwrap();
    r1.video_files = Some(vec![f.to_string_lossy().into_owned()]);
    history.record_download(r1);
    history.record_download(record("job2", &["S01E02"], 200));
    save_history(&store, &history);
    let rows = commands::episode_history_rows(&store, "s1").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].job_id, "job2");
    assert_eq!(rows[0].presence_key, "unknown");
    assert_eq!(rows[1].presence_key, "found");
    assert!(rows[1].can_open);
    assert_eq!(rows[1].episode_keys, vec!["S01E01"]);
}

#[test]
fn transact_applies_changes_onto_latest_history() {
    // C1: a writer that loaded its snapshot earlier must not clobber a
    // completion noted meanwhile; its changes apply onto the latest file.
    let (_dir, store) = store_in("transactlatest");
    let mut history = EpisodeHistory::default();
    history.record_download(record("job1", &["S01E01"], 100));
    save_history(&store, &history);
    let _snapshot = history.clone();
    assert!(EpisodeHistory::note_completion(&store, "job1", Some(150), Some("/dl"), None).unwrap());
    let changed = EpisodeHistory::transact_history(&store, |latest| {
        let mut changed = latest.record_download(record("job2", &["S01E02"], 200));
        changed |= latest.mark_completed("job2", Some(260), Some("/dl2"), None);
        changed
    })
    .unwrap();
    assert!(changed);
    let loaded = load_history(&store);
    assert_eq!(loaded.records.len(), 2, "{loaded:?}");
    let first = loaded.records.iter().find(|r| r.job_id == "job1").unwrap();
    assert_eq!(first.completed_at, Some(150), "meanwhile completion kept");
    assert_eq!(first.location.as_deref(), Some("/dl"));
    let second = loaded.records.iter().find(|r| r.job_id == "job2").unwrap();
    assert_eq!(second.completed_at, Some(260));
}

#[test]
fn unreadable_history_is_distinct_and_never_overwritten() {
    let (dir, store) = store_in("unreadable");
    let path = dir.join("episode_history.json");
    std::fs::write(&path, b"not json").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"also not json").unwrap();
    let entry = store.episode_history_entry();
    assert!(
        matches!(
            &entry,
            pixeltorrent::store::EpisodeHistoryEntry::Unreadable(
                pixeltorrent::store::StoreError::Corrupt { .. }
            )
        ),
        "{entry:?}"
    );
    assert!(EpisodeHistory::seed_if_missing(&store, &[]).is_err());
    assert!(EpisodeHistory::note_completion(&store, "job1", Some(1), Some("/dl"), None).is_err());
    assert!(
        EpisodeHistory::transact_history(&store, |h| h.record_download(record(
            "job1",
            &["S01E01"],
            1
        )))
        .is_err()
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"not json",
        "original untouched"
    );
    assert_eq!(
        std::fs::read(dir.join("episode_history.json.bak")).unwrap(),
        b"also not json"
    );
}

#[test]
fn history_transactions_are_serialized_across_store_clones() {
    // I1: cloned Store handles (completion hook, Set location) share one
    // transaction lock, so concurrent updates cannot lose each other.
    let (_dir, store) = store_in("serialized");
    let mut history = EpisodeHistory::default();
    for i in 0..8 {
        history.record_download(record(&format!("job{i}"), &[&format!("S01E{i:02}")], 100));
    }
    save_history(&store, &history);
    let mut handles = Vec::new();
    for i in 0..8 {
        let store = store.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..5 {
                EpisodeHistory::note_completion(
                    &store,
                    &format!("job{i}"),
                    Some(150),
                    Some("/dl"),
                    None,
                )
                .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let loaded = load_history(&store);
    assert_eq!(loaded.records.len(), 8);
    for r in &loaded.records {
        assert_eq!(r.completed_at, Some(150), "{r:?}");
        assert_eq!(r.location.as_deref(), Some("/dl"), "{r:?}");
    }
}

#[test]
fn presence_layouts_and_quality_text() {
    // I3 layouts with known video files: flat (shared root), subfolder,
    // and a single-file torrent whose location is the file itself.
    let dir = fresh_dir("presence-layouts");
    let root = dir.join("downloads");
    let sub = root.join("Show");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("ep.mkv"), b"x").unwrap();
    std::fs::write(root.join("flat.mkv"), b"x").unwrap();
    let mut flat = record("flat", &["S01E01"], 100);
    flat.completed_at = Some(150);
    flat.location = Some(root.to_string_lossy().into_owned());
    flat.video_files = Some(vec![root.join("flat.mkv").to_string_lossy().into_owned()]);
    assert_eq!(
        flat.presence(),
        Presence::Found,
        "flat layout in shared root"
    );
    let mut nested = record("nested", &["S01E02"], 100);
    nested.completed_at = Some(150);
    nested.location = Some(sub.to_string_lossy().into_owned());
    nested.video_files = Some(vec![sub.join("ep.mkv").to_string_lossy().into_owned()]);
    assert_eq!(nested.presence(), Presence::Found, "subfolder layout");
    let mut single = record("single", &["S01E03"], 100);
    single.completed_at = Some(150);
    single.location = Some(sub.join("ep.mkv").to_string_lossy().into_owned());
    assert_eq!(
        single.presence(),
        Presence::Found,
        "location is the file itself"
    );
    let mut missing = flat.clone();
    missing.video_files = Some(vec![root.join("gone.mkv").to_string_lossy().into_owned()]);
    assert_eq!(
        missing.presence(),
        Presence::NotFound,
        "known file gone even though root exists"
    );
    // M1: no recognised quality is Unknown, not SD; a parsed SD stays SD.
    let series = Series::new("s1", "Show");
    let mut m = batch_match(JobAction::Add);
    m.parsed.resolution = None;
    m.parsed.quality = None;
    let unknown = EpisodeRecord::from_match(&series, &m, "jobq", "Show S01E01", 100).unwrap();
    assert_eq!(unknown.quality_text(), "Unknown");
    m.parsed.quality = Some(pixeltorrent::release::Quality::Sd);
    let sd = EpisodeRecord::from_match(&series, &m, "jobsd", "Show S01E01 480p", 100).unwrap();
    assert_eq!(sd.quality_text(), "SD");
}

#[test]
fn restored_done_job_seed_goal_removal_captures_history() {
    // I2: a job restored with a completion time reaches its seeding goal
    // without a fresh completion event; the removal boundary must still
    // capture location, files and completion time for history.
    let (dir, store) = store_in("restoredgoal");
    let backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 100)]);
    let mut backend = backend;
    backend.stats = TorrentStats {
        size_bytes: 100,
        downloaded_bytes: 100,
        ..Default::default()
    };
    let dl = dir.join("dl");
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dl.to_string_lossy().into_owned(),
        )
        .unwrap();
    let content = engine.content_dir("aa");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("ep.mkv"), b"x").unwrap();
    engine.tick_elapsed(1);
    assert_eq!(engine.jobs()[0].state, JobState::Done);
    for done in engine.take_completions() {
        engine.completion_handled(&done).unwrap();
    }
    engine.save_all().unwrap();
    drop(engine);
    let backend2 = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 100)]);
    let mut backend2 = backend2;
    backend2.stats = TorrentStats {
        size_bytes: 100,
        downloaded_bytes: 100,
        ..Default::default()
    };
    let mut engine2 = engine_with(&dir, backend2, 5);
    engine2.load_resumes().unwrap();
    assert!(
        engine2.details("aa").unwrap().completed_at.is_some(),
        "restored completion time"
    );
    engine2.resume("aa").unwrap();
    engine2.set_seeding(0.0, 1, true);
    let engine2 = Mutex::new(engine2);
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    {
        let mut e = engine2.lock().unwrap();
        e.tick_elapsed(2);
    }
    assert!(
        engine2.lock().unwrap().jobs().is_empty(),
        "seed goal removed the job"
    );
    let notes = autorun::handle_completions(&engine2, &store, &Automation::default());
    assert!(notes.is_empty(), "{notes:?}");
    let loaded = load_history(&store);
    assert!(loaded.records[0].completed_at.is_some(), "{loaded:?}");
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(content.to_string_lossy().as_ref())
    );
    assert_eq!(loaded.records[0].presence(), Presence::Found, "{loaded:?}");
}

#[test]
fn moved_location_uses_pre_move_file_list() {
    // I4: after a move the job may have no backend handle left to list
    // files from, so the new paths come from the pre-move list.
    let (dir, store) = store_in("premovenames");
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    let new_content = dir.join("new").join("Show");
    std::fs::create_dir_all(&new_content).unwrap();
    std::fs::write(new_content.join("ep.mkv"), b"x").unwrap();
    assert!(
        commands::note_job_location_at(&store, "aa", &new_content, &["ep.mkv".to_owned()]).unwrap()
    );
    let loaded = load_history(&store);
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(new_content.to_string_lossy().as_ref())
    );
    assert_eq!(
        loaded.records[0].video_files,
        Some(vec![new_content
            .join("ep.mkv")
            .to_string_lossy()
            .into_owned()])
    );
}

#[test]
fn rows_from_owned_snapshot() {
    // I6: rows are built from an owned snapshot taken under the locks, so
    // presence checks can run after the locks are released.
    let dir = fresh_dir("rowsfrom");
    let mut history = EpisodeHistory::default();
    let mut r1 = record("job1", &["S01E01"], 100);
    r1.completed_at = Some(150);
    r1.location = Some(dir.to_string_lossy().into_owned());
    let f = dir.join("ep.mkv");
    std::fs::write(&f, b"x").unwrap();
    r1.video_files = Some(vec![f.to_string_lossy().into_owned()]);
    history.record_download(r1);
    let owned: Vec<EpisodeRecord> = history.for_series("s1").into_iter().cloned().collect();
    drop(history);
    let rows = commands::episode_history_rows_from(&owned);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].presence_key, "found");
    assert!(rows[0].can_open);
}

#[test]
fn removal_history_save_failure_and_unreadable() {
    // I7: a failed save aborts removal; an already unreadable history
    // does not (the job is removed and the caller shows the message).
    let (dir, store) = store_in("removalhistfail");
    let backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    // A directory where the history file belongs: history cannot be read
    // (I/O error, not corruption), so removal may proceed with a warning.
    std::fs::remove_file(dir.join("episode_history.json")).unwrap();
    std::fs::create_dir(dir.join("episode_history.json")).unwrap();
    let outcome =
        commands::note_locations_before_removal(&engine, &store, &["aa".to_owned()]).unwrap();
    assert_eq!(outcome, commands::PreRemovalHistory::Unreadable);
    // A real failed save (history readable, but the temp file cannot be
    // created because a directory blocks it) keeps the job: removing that
    // blocker lets the note and then the removal succeed.
    let (dir3, store3) = store_in("removalhistsavefail");
    let backend3 = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine3 = engine_with(&dir3, backend3, 5);
    engine3
        .add(
            "aa".into(),
            "Show ep".into(),
            dir3.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let mut history3 = EpisodeHistory::default();
    history3.record_download(record("aa", &["S01E01"], 100));
    save_history(&store3, &history3);
    std::fs::create_dir(dir3.join("episode_history.tmp")).unwrap();
    let err =
        commands::note_locations_before_removal(&engine3, &store3, &["aa".to_owned()]).unwrap_err();
    assert!(!err.message.is_empty());
    assert!(
        engine3.jobs().iter().any(|j| j.id == "aa"),
        "job kept when history cannot be saved"
    );
    std::fs::remove_dir(dir3.join("episode_history.tmp")).unwrap();
    assert_eq!(
        commands::note_locations_before_removal(&engine3, &store3, &["aa".to_owned()]).unwrap(),
        commands::PreRemovalHistory::Noted
    );
    commands::remove_job(&mut engine3, "aa", false).unwrap();
    // Unreadable (corrupt) history: removal may proceed.
    let (dir2, store2) = store_in("removalhistcorrupt");
    std::fs::write(dir2.join("episode_history.json"), b"garbage").unwrap();
    std::fs::write(dir2.join("episode_history.json.bak"), b"garbage").unwrap();
    let backend2 = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine2 = engine_with(&dir2, backend2, 5);
    engine2
        .add(
            "aa".into(),
            "Show ep".into(),
            dir2.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let outcome =
        commands::note_locations_before_removal(&engine2, &store2, &["aa".to_owned()]).unwrap();
    assert_eq!(outcome, commands::PreRemovalHistory::Unreadable);
    commands::remove_job(&mut engine2, "aa", false).unwrap();
}

#[test]
fn poll_write_applies_only_poll_records_and_notes() {
    // C1+M1 through the production poll-write function: a restore that
    // landed during the fetch keeps its records, this poll's record is
    // added with its real (unknown) quality, and nothing is seeded from
    // the series snapshot (which would create an SD duplicate first).
    let (dir, store) = store_in("pollwrite");
    let restored = record("zz", &["S09E09"], 50);
    save_history(
        &store,
        &EpisodeHistory {
            records: vec![restored.clone()],
        },
    );
    let mut poll_rec = record("aa", &["S01E01"], 100);
    poll_rec.release_title = "Show S01E01".into();
    poll_rec.resolution = String::new();
    poll_rec.quality_rank = 255;
    let note = pixeltorrent::history::HistoryNote {
        job_id: "aa".into(),
        location: dir.join("dl").to_string_lossy().into_owned(),
        files: Vec::new(),
        completed_at: None,
    };
    commands::apply_poll_episode_history(&store, &[poll_rec], &[note]).unwrap();
    let loaded = load_history(&store);
    assert_eq!(loaded.records.len(), 2, "{loaded:?}");
    assert!(
        loaded.records.iter().any(|r| r.job_id == "zz"),
        "restore kept"
    );
    let aa = loaded.records.iter().find(|r| r.job_id == "aa").unwrap();
    assert_eq!(aa.quality_text(), "Unknown");
    assert_eq!(
        aa.location.as_deref(),
        Some(dir.join("dl").to_string_lossy().as_ref())
    );
}

#[test]
fn seeding_keeps_unknown_quality_unknown() {
    // M1: an episode recorded from a release with no recognised quality
    // seeds as Unknown, not SD; a parsed SD stays SD.
    let mut series = Series::new("s1", "Show");
    let mut unknown = batch_match(JobAction::Add);
    unknown.parsed.resolution = None;
    unknown.parsed.quality = None;
    pixeltorrent::series::record_episode(
        &mut series,
        &unknown,
        "jobu",
        "Show S01E01",
        "link-u",
        100,
    );
    let mut sd = batch_match(JobAction::Add);
    sd.keys = vec!["S01E03".into()];
    sd.episodes = vec![(Some(1), 3)];
    sd.parsed.resolution = None;
    sd.parsed.quality = Some(release::Quality::Sd);
    pixeltorrent::series::record_episode(
        &mut series,
        &sd,
        "jobs",
        "Show S01E03 480p",
        "link-s",
        100,
    );
    let mut history = EpisodeHistory::default();
    assert!(history.seed_from_series(&[series]));
    let u = history.records.iter().find(|r| r.job_id == "jobu").unwrap();
    assert_eq!(u.quality_text(), "Unknown", "{u:?}");
    let s = history.records.iter().find(|r| r.job_id == "jobs").unwrap();
    assert_eq!(s.quality_text(), "SD", "{s:?}");
}

#[test]
fn seed_if_missing_distinguishes_missing_loaded_unreadable() {
    // I1/startup: seeding happens only when the file is missing; an
    // unreadable file errors and is left untouched.
    let (dir, store) = store_in("seedmissing");
    let series = series_with_episodes();
    assert_eq!(
        EpisodeHistory::seed_if_missing(&store, std::slice::from_ref(&series)).unwrap(),
        (true, None)
    );
    assert!(!load_history(&store).records.is_empty());
    assert_eq!(
        EpisodeHistory::seed_if_missing(&store, &[series]).unwrap(),
        (false, None)
    );
    let (dir2, store2) = store_in("seedunreadable");
    std::fs::write(dir2.join("episode_history.json"), b"garbage").unwrap();
    std::fs::write(dir2.join("episode_history.json.bak"), b"garbage").unwrap();
    assert!(EpisodeHistory::seed_if_missing(&store2, &[]).is_err());
    assert_eq!(
        std::fs::read(dir2.join("episode_history.json")).unwrap(),
        b"garbage"
    );
    let _ = dir;
}

#[test]
fn restore_with_history_replaces_unreadable_after_preserving_copy() {
    // N1: the unreadable file is copied aside first, then the backup's
    // history replaces it; the restore as a whole succeeds.
    let (_srcdir, srcstore) = store_in("restoresrc");
    let mut history = EpisodeHistory::default();
    history.record_download(record("job9", &["S01E09"], 300));
    save_history(&srcstore, &history);
    let created = backup::create(&srcstore, 1000).unwrap();
    let (dir, store) = store_in("restoreunreadable");
    std::fs::write(dir.join("episode_history.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    let summary = backup::restore(&store, &created).unwrap();
    assert!(summary.history_replaced);
    assert!(summary.history_unreadable);
    assert_eq!(load_history(&store), history);
    let copies = damaged_copies(&dir, "episode_history");
    assert!(
        copies.iter().any(|(_, b)| b.as_slice() == b"garbage-main"),
        "a copy of the unreadable original is kept: {copies:?}"
    );
}

#[test]
fn restore_without_history_leaves_unreadable_and_restores_rest() {
    // N1: no history in the backup -> the unreadable file is left alone,
    // everything else is restored, and the summary says so.
    let (_srcdir, srcstore) = store_in("restoreoldsrc");
    let created = backup::create(&srcstore, 1000).unwrap();
    let json = backup::to_json(&created).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value.as_object_mut().unwrap().remove("episode_history");
    let old = backup::parse(&serde_json::to_string(&value).unwrap()).unwrap();
    let (dir, store) = store_in("restoreoldunreadable");
    std::fs::write(dir.join("episode_history.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    let summary = backup::restore(&store, &old).unwrap();
    assert!(!summary.history_replaced);
    assert!(summary.history_unreadable);
    assert!(summary.to_string().contains("unreadable"), "{summary}");
    assert_eq!(
        std::fs::read(dir.join("episode_history.json")).unwrap(),
        b"garbage-main",
        "unreadable file left alone"
    );
    assert!(matches!(
        store.episode_history_entry(),
        pixeltorrent::store::EpisodeHistoryEntry::Unreadable(_)
    ));
}

#[test]
fn restore_history_notice_wording() {
    // I8: the pre-restore confirmation text must state the history outcome
    // for every combination of backup contents and current file state.
    use pixeltorrent::store::EpisodeHistoryEntry;
    let (_d, s) = store_in("notice-src");
    let with_history = backup::create(&s, 1).unwrap();
    let (_d2, s2) = store_in("notice-src2");
    let mut without_history = backup::create(&s2, 1).unwrap();
    without_history.episode_history = None;
    let loaded = EpisodeHistoryEntry::Loaded(EpisodeHistory::default());
    let unreadable = EpisodeHistoryEntry::Unreadable(pixeltorrent::store::StoreError::Io(
        std::io::Error::other("x"),
    ));
    let missing = EpisodeHistoryEntry::Missing;
    assert!(backup::restore_history_notice(&with_history, &loaded).contains("replace"));
    assert!(backup::restore_history_notice(&with_history, &missing).contains("replace"));
    let both = backup::restore_history_notice(&with_history, &unreadable);
    assert!(
        both.contains("unreadable") && both.contains("replace"),
        "{both}"
    );
    assert!(backup::restore_history_notice(&without_history, &loaded).contains("kept"));
    let left = backup::restore_history_notice(&without_history, &unreadable);
    assert!(
        left.contains("unreadable") && left.contains("left unchanged"),
        "{left}"
    );
}

#[test]
fn paused_job_set_location_move_updates_history_paths() {
    // I4 through the real set_location path: after the move the paused job
    // has no backend handle, so new history paths must come from the
    // pre-move file list, not a fresh listing.
    let dir = fresh_dir("histpausedmove");
    let old_root = dir.join("old");
    let new_root = dir.join("new");
    let old_content = old_root.join("Show");
    let new_content = new_root.join("Show");
    std::fs::create_dir_all(&old_content).unwrap();
    let data = pattern(16384, 3);
    std::fs::write(old_content.join("f0.mkv"), &data).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&old_content))));
    let backend = Fake::with_torrent(torrent, vec![("f0.mkv", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    EpisodeHistory::note_completion(
        &store,
        "aa",
        Some(120),
        Some(old_content.to_string_lossy().as_ref()),
        Some(&[old_content.join("f0.mkv").to_string_lossy().into_owned()]),
    )
    .unwrap();
    let engine = Mutex::new({
        let mut e = engine_with(&dir, backend, 5);
        e.add_import(
            "aa".into(),
            "Show".into(),
            old_root.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            false,
        )
        .unwrap();
        e.pause("aa").unwrap();
        assert_eq!(e.jobs()[0].state, JobState::Paused);
        e
    });
    common::set_location(
        &engine,
        &store,
        "aa",
        &new_root.to_string_lossy(),
        LocationMode::Move,
    )
    .unwrap();
    let loaded = load_history(&store);
    assert_eq!(
        loaded.records[0].video_files,
        Some(vec![new_content
            .join("f0.mkv")
            .to_string_lossy()
            .into_owned()]),
        "{loaded:?}"
    );
    assert_eq!(loaded.records[0].presence(), Presence::Found);
}

fn restored_engine(tag: &str) -> (PathBuf, Store, Mutex<pixeltorrent::engine::Engine<Fake>>) {
    // Engine 1 finishes the job and persists its resume; engine 2 restores
    // it with a completion time but no fresh completion event.
    let (dir, store) = store_in(tag);
    let mut backend = finished_backend();
    backend.stats = TorrentStats {
        size_bytes: 100,
        downloaded_bytes: 100,
        ..Default::default()
    };
    let dl = dir.join("dl");
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dl.to_string_lossy().into_owned(),
        )
        .unwrap();
    let content = engine.content_dir("aa");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("ep.mkv"), b"x").unwrap();
    engine.tick_elapsed(1);
    assert_eq!(engine.jobs()[0].state, JobState::Done);
    for done in engine.take_completions() {
        engine.completion_handled(&done).unwrap();
    }
    engine.save_all().unwrap();
    drop(engine);
    let mut engine2 = engine_with(&dir, finished_backend(), 5);
    engine2.load_resumes().unwrap();
    assert!(engine2.details("aa").unwrap().completed_at.is_some());
    engine2.resume("aa").unwrap();
    engine2.set_seeding(0.0, 1, true);
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    (dir, store, Mutex::new(engine2))
}

#[test]
fn seed_goal_removal_publishes_snapshot_when_remove_fails_after_drop() {
    // I2 error path: remove() drops the job, then fails cleaning the
    // resume (its path is now a directory). The history snapshot must
    // still be published because the job really left the queue.
    let (dir, store, engine) = restored_engine("goalremovefail");
    let resume_path = dir.join("resumes").join("aa.json");
    std::fs::remove_file(&resume_path).unwrap();
    std::fs::create_dir(&resume_path).unwrap();
    {
        let mut e = engine.lock().unwrap();
        e.tick_elapsed(2);
    }
    assert!(engine.lock().unwrap().jobs().is_empty(), "job really left");
    let notes = autorun::handle_completions(&engine, &store, &Automation::default());
    assert!(notes.is_empty(), "{notes:?}");
    let loaded = load_history(&store);
    assert!(loaded.records[0].completed_at.is_some(), "{loaded:?}");
    assert_eq!(loaded.records[0].presence(), Presence::Found, "{loaded:?}");
}

#[test]
fn seed_goal_removed_restored_job_does_not_move_or_script_again() {
    // N2: the removal-boundary snapshot is history-only; the completion
    // script and move-on-completion must not run a second time for it.
    let (dir, store, engine) = restored_engine("goalnorepeat");
    let content = dir.join("dl").join("Show ep");
    let dest = dir.join("done");
    let out = dir.join("script-ran.txt");
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        script_enabled: true,
        script_cmd: format!("echo ran > \"{}\"", out.display()),
        ..Default::default()
    };
    {
        let mut e = engine.lock().unwrap();
        e.tick_elapsed(2);
    }
    assert!(engine.lock().unwrap().jobs().is_empty());
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.is_empty(), "{notes:?}");
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(!out.exists(), "completion script must not run again");
    assert!(!dest.exists(), "move must not run again");
    assert!(
        content.join("ep.mkv").exists(),
        "files stay where they were"
    );
    let loaded = load_history(&store);
    assert!(loaded.records[0].completed_at.is_some(), "{loaded:?}");
}

#[test]
fn sync_uses_stored_completion_for_paused_restored_job() {
    // Small fix: dialog sync must honour a stored completion time even
    // when the restored job is paused rather than Done.
    let (dir, store) = store_in("syncpaused");
    let mut engine = engine_with(&dir, finished_backend(), 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let content = engine.content_dir("aa");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("ep.mkv"), b"x").unwrap();
    engine.tick_elapsed(1);
    assert_eq!(engine.jobs()[0].state, JobState::Done);
    engine.save_all().unwrap();
    drop(engine);
    let mut engine2 = engine_with(&dir, finished_backend(), 5);
    engine2.load_resumes().unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    commands::sync_series_history(&engine2, &store, "s1").unwrap();
    let loaded = load_history(&store);
    assert!(
        loaded.records[0].completed_at.is_some(),
        "stored completion used even though job is not Done: {loaded:?}"
    );
}

#[test]
fn rows_from_checks_files_after_snapshot() {
    // I6: rows are built from an owned snapshot; a file deleted after the
    // snapshot (locks released) is reported Not found by rows_from.
    let dir = fresh_dir("rowsafter");
    let mut history = EpisodeHistory::default();
    let mut r1 = record("job1", &["S01E01"], 100);
    r1.completed_at = Some(150);
    let f = dir.join("ep.mkv");
    std::fs::write(&f, b"x").unwrap();
    r1.location = Some(dir.to_string_lossy().into_owned());
    r1.video_files = Some(vec![f.to_string_lossy().into_owned()]);
    history.record_download(r1);
    let owned: Vec<EpisodeRecord> = history.for_series("s1").into_iter().cloned().collect();
    drop(history);
    std::fs::remove_file(&f).unwrap();
    let rows = commands::episode_history_rows_from(&owned);
    assert_eq!(rows[0].presence_key, "not-found");
    assert!(!rows[0].can_open);
}

#[test]
fn quality_text_decided_by_title_for_legacy_ranks() {
    // M1: Unknown vs SD comes from parsing the stored release title, so it
    // works for rank-0 old entries, rank-255 interim files, and new records.
    let mut rec = record("jobq", &["S01E01"], 100);
    rec.release_title = "Show S01E01 480p".into();
    rec.quality_rank = 255;
    rec.resolution = "480p".into();
    assert_eq!(rec.quality_text(), "SD", "255 file with SD title");
    rec.release_title = "Show S01E01".into();
    rec.resolution = String::new();
    assert_eq!(rec.quality_text(), "Unknown", "255 file, plain title");
    rec.quality_rank = 0;
    assert_eq!(rec.quality_text(), "Unknown", "legacy rank 0, plain title");
    rec.release_title = "Show S01E01 1080p".into();
    assert_eq!(rec.quality_text(), "HD", "legacy rank 0, HD title");
    rec.release_title = "Show S01E01".into();
    rec.quality_rank = 1;
    assert_eq!(rec.quality_text(), "HD", "rank 1 fallback kept");
}

#[test]
fn failed_heal_never_rotates_corrupt_main_over_good_bak() {
    // N1b: corrupt main + good .bak; a blocked repair/write must leave the
    // good .bak byte-for-byte unchanged, and a later successful write must
    // not rotate the corrupt main over it either.
    let (dir, store) = store_in("healnorotate");
    let mut bak_history = EpisodeHistory::default();
    bak_history.record_download(record("jobb", &["S01E02"], 100));
    let bak_bytes = serde_json::to_vec_pretty(&bak_history).unwrap();
    std::fs::write(dir.join("episode_history.json"), b"corrupt-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    let load = store.episode_history_load();
    assert!(matches!(
        load.entry,
        pixeltorrent::store::EpisodeHistoryEntry::Loaded(_)
    ));
    assert!(
        load.recovery_warning.is_some(),
        "failed heal carries a warning"
    );
    let err =
        EpisodeHistory::note_completion(&store, "jobb", Some(150), Some("/dl"), None).unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(
        std::fs::read(dir.join("episode_history.json.bak")).unwrap(),
        bak_bytes,
        ".bak byte-for-byte unchanged after failed heal+write"
    );
    assert_eq!(
        std::fs::read(dir.join("episode_history.json")).unwrap(),
        b"corrupt-main"
    );
    std::fs::remove_dir(dir.join("episode_history.tmp")).unwrap();
    assert!(EpisodeHistory::note_completion(&store, "jobb", Some(150), Some("/dl"), None).unwrap());
    assert_eq!(
        std::fs::read(dir.join("episode_history.json.bak")).unwrap(),
        bak_bytes,
        ".bak still not overwritten by the corrupt main"
    );
    let loaded = load_history(&store);
    assert_eq!(loaded.records[0].completed_at, Some(150));
}

#[test]
fn successful_heal_has_no_warning_and_repairs_main() {
    // C2: a successful .bak heal needs no warning and repairs the main file.
    let (dir, store) = store_in("healok");
    let mut bak_history = EpisodeHistory::default();
    bak_history.record_download(record("jobb", &["S01E02"], 100));
    let bak_bytes = serde_json::to_vec_pretty(&bak_history).unwrap();
    std::fs::write(dir.join("episode_history.json"), b"corrupt-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    let load = store.episode_history_load();
    assert!(
        load.recovery_warning.is_none(),
        "{:?}",
        load.recovery_warning
    );
    assert_eq!(
        std::fs::read(dir.join("episode_history.json")).unwrap(),
        bak_bytes,
        "main healed from .bak"
    );
}

#[test]
fn restore_later_failure_rolls_history_back() {
    // N1a: history step runs first; when a later restore step fails, the
    // previous history is put back and the restore reports failure.
    let (dir, store) = store_in("restorerollback");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    save_history(&store, &prev);
    let (_sdir, sstore) = store_in("restorerollback-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    save_history(&sstore, &newer);
    let mut created = backup::create(&sstore, 1000).unwrap();
    // Make the settings step fail: its save_path is an existing file.
    let blocker = dir.join("blocker-file");
    std::fs::write(&blocker, b"x").unwrap();
    created.settings.save_path = blocker.to_string_lossy().into_owned();
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(load_history(&store), prev, "previous history restored");
}

#[test]
fn restore_history_failure_changes_nothing_else() {
    // N1a: when the history step itself fails, no other file has changed.
    let (dir, store) = store_in("restorehistfail");
    let prev_settings = store.load_settings().unwrap();
    std::fs::write(dir.join("episode_history.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    let (_sdir, sstore) = store_in("restorehistfail-src");
    let mut created = backup::create(&sstore, 1000).unwrap();
    created.settings.save_path = dir.join("new-save").to_string_lossy().into_owned();
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(store.load_settings().unwrap(), prev_settings);
    assert_eq!(
        std::fs::read(dir.join("episode_history.json")).unwrap(),
        b"garbage-main"
    );
    assert!(!dir.join("new-save").exists());
}

#[test]
fn dialog_sync_does_not_seed_when_history_loaded() {
    // I1: sync must not seed records into a loaded history file (a restore
    // may have deliberately left them out); seeding is Missing-only.
    let (dir, store) = store_in("syncnoseed");
    store
        .save_series(std::slice::from_ref(&series_with_episodes()))
        .unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("junk", &["S99E99"], 1));
    save_history(&store, &history);
    let engine = engine_with(
        &dir,
        Fake::with_torrent(Arc::new(Mutex::new(None)), vec![]),
        5,
    );
    commands::sync_series_history(&engine, &store, "s1").unwrap();
    let loaded = load_history(&store);
    assert_eq!(
        loaded.records.len(),
        1,
        "no seeded records added: {loaded:?}"
    );
    assert_eq!(loaded.records[0].job_id, "junk");
}

#[test]
fn remove_jobs_with_history_keeps_jobs_on_save_failure() {
    // I7 through the one lib function confirm_remove calls: note, then
    // remove-or-keep. A failed save keeps every selected job; unreadable
    // history removes with a notice.
    let (dir, store) = store_in("removewithhist");
    let backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine = engine_with(&dir, backend, 5);
    for id in ["aa", "bb", "cc"] {
        engine
            .add(
                id.into(),
                "Show ep".into(),
                dir.join("dl").to_string_lossy().into_owned(),
            )
            .unwrap();
    }
    let mut history = EpisodeHistory::default();
    for id in ["aa", "bb", "cc"] {
        history.record_download(record(id, &["S01E01"], 100));
    }
    save_history(&store, &history);
    let ids: Vec<String> = ["aa", "bb", "cc"].iter().map(|s| s.to_string()).collect();
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    let result = commands::remove_jobs_with_history(&mut engine, &store, &ids, false);
    assert!(result.is_err(), "save failure is an error");
    assert_eq!(engine.jobs().len(), 3, "every selected job kept");
    std::fs::remove_dir(dir.join("episode_history.tmp")).unwrap();
    let report = commands::remove_jobs_with_history(&mut engine, &store, &ids, false).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.history_notice.is_none());
    assert!(engine.jobs().is_empty(), "all removed after note succeeds");
    // Unreadable history: removal proceeds with a warning notice.
    let (dir2, store2) = store_in("removewithhist2");
    std::fs::write(dir2.join("episode_history.json"), b"garbage").unwrap();
    std::fs::write(dir2.join("episode_history.json.bak"), b"garbage").unwrap();
    let mut engine2 = engine_with(
        &dir2,
        Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]),
        5,
    );
    engine2
        .add(
            "aa".into(),
            "Show ep".into(),
            dir2.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let report =
        commands::remove_jobs_with_history(&mut engine2, &store2, &["aa".to_owned()], false)
            .unwrap();
    assert!(report.history_notice.is_some());
    assert!(engine2.jobs().is_empty());
}

#[test]
fn dialog_snapshot_rows_checks_run_lock_free() {
    // I6: the whole dialog sequence is one lib call (lock, snapshot,
    // unlock, file checks); while its probe blocks inside the checks,
    // both locks can be taken from this thread.
    let (dir, store) = store_in("dialoglocks");
    let f = dir.join("ep.mkv");
    std::fs::write(&f, b"x").unwrap();
    let mut history = EpisodeHistory::default();
    let mut r1 = record("job1", &["S01E01"], 100);
    r1.completed_at = Some(150);
    r1.location = Some(dir.to_string_lossy().into_owned());
    r1.video_files = Some(vec![f.to_string_lossy().into_owned()]);
    history.record_download(r1);
    save_history(&store, &history);
    store
        .save_series(std::slice::from_ref(&series_with_episodes()))
        .unwrap();
    let engine_arc = Arc::new(Mutex::new(engine_with(
        &dir,
        Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]),
        5,
    )));
    let store_arc = Arc::new(Mutex::new(store));
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let probe = move || {
        let _ = started_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
    };
    let engine2 = engine_arc.clone();
    let store2 = store_arc.clone();
    let dialog_thread = std::thread::spawn(move || {
        commands::episode_history_dialog_rows_with_probe(
            || {
                let engine = engine2.lock().unwrap();
                let store = store2.lock().unwrap();
                commands::episode_history_dialog_snapshot(&engine, &store, "s1")
            },
            &probe,
        )
        .unwrap()
    });
    started_rx.recv().unwrap();
    // Both locks are free while the file check is blocked in the probe.
    assert!(
        engine_arc.try_lock().is_ok(),
        "engine lock free during checks"
    );
    assert!(
        store_arc.try_lock().is_ok(),
        "store lock free during checks"
    );
    let _ = release_tx.send(());
    let (data, rows) = dialog_thread.join().unwrap();
    assert_eq!(data.records.len(), 1, "{:?}", data.records);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].presence_key, "found");
}

// N1a (fix round 4): a restore that fails after the history step restores
// BOTH history files byte for byte, in every starting state.
fn hist_file_bytes(dir: &std::path::Path) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let main = std::fs::read(dir.join("episode_history.json")).ok();
    let bak = std::fs::read(dir.join("episode_history.json.bak")).ok();
    (main, bak)
}

fn backup_with_history(src: &Store, history: &EpisodeHistory) -> backup::Backup {
    save_history(src, history);
    backup::create(src, 1000).unwrap()
}

fn block_settings(dir: &std::path::Path) {
    // The settings step of restore fails when its temp path is a directory
    // (the snapshot itself must still read settings.json fine).
    std::fs::create_dir(dir.join("settings.tmp")).unwrap();
}

#[test]
fn restore_failure_keeps_absent_history_absent() {
    let (dir, store) = store_in("restorefailabsent");
    let (_sdir, sstore) = store_in("restorefailabsent-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let created = backup_with_history(&sstore, &newer);
    block_settings(&dir);
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(
        hist_file_bytes(&dir),
        (None, None),
        "no history file may appear after a failed restore"
    );
}

#[test]
fn restore_failure_restores_healthy_history_and_bak() {
    let (dir, store) = store_in("restorefailhealthy");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    let mut older = EpisodeHistory::default();
    older.record_download(record("older", &["S01E01"], 90));
    let main_bytes = serde_json::to_vec_pretty(&prev).unwrap();
    let bak_bytes = serde_json::to_vec_pretty(&older).unwrap();
    std::fs::write(dir.join("episode_history.json"), &main_bytes).unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    let (_sdir, sstore) = store_in("restorefailhealthy-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let created = backup_with_history(&sstore, &newer);
    block_settings(&dir);
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(
        hist_file_bytes(&dir),
        (Some(main_bytes), Some(bak_bytes)),
        "rejected history must not rotate into .bak"
    );
}

#[test]
fn restore_failure_restores_corrupt_main_and_good_bak() {
    let (dir, store) = store_in("restorefailcorrupt");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    let bak_bytes = serde_json::to_vec_pretty(&prev).unwrap();
    std::fs::write(dir.join("episode_history.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    let (_sdir, sstore) = store_in("restorefailcorrupt-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let created = backup_with_history(&sstore, &newer);
    block_settings(&dir);
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(
        hist_file_bytes(&dir),
        (Some(b"garbage-main".to_vec()), Some(bak_bytes))
    );
}

#[test]
fn restore_failure_restores_both_corrupt_and_keeps_copy() {
    let (dir, store) = store_in("restorefailboth");
    std::fs::write(dir.join("episode_history.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    let (_sdir, sstore) = store_in("restorefailboth-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let created = backup_with_history(&sstore, &newer);
    block_settings(&dir);
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(
        hist_file_bytes(&dir),
        (
            Some(b"garbage-main".to_vec()),
            Some(b"garbage-bak".to_vec())
        )
    );
    assert!(
        damaged_copies(&dir, "episode_history")
            .iter()
            .any(|(_, b)| b.as_slice() == b"garbage-main"),
        "a copy of the unreadable original is kept"
    );
}

#[test]
fn restore_with_unreadable_main_file_fails_before_changes() {
    let (dir, store) = store_in("restorefailunreadable");
    // A directory where the main file belongs: exists but cannot be read.
    std::fs::create_dir(dir.join("episode_history.json")).unwrap();
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    let bak_bytes = serde_json::to_vec_pretty(&prev).unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    let (_sdir, sstore) = store_in("restorefailunreadable-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let created = backup_with_history(&sstore, &newer);
    assert!(backup::restore(&store, &created).is_err());
    assert!(dir.join("episode_history.json").is_dir());
    assert_eq!(
        std::fs::read(dir.join("episode_history.json.bak")).unwrap(),
        bak_bytes
    );
    assert!(!dir.join("settings.json").exists(), "nothing else changed");
}

#[test]
fn restore_failure_old_backup_without_history_restores_bytes() {
    let (dir, store) = store_in("restorefailold");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    let mut older = EpisodeHistory::default();
    older.record_download(record("older", &["S01E01"], 90));
    let main_bytes = serde_json::to_vec_pretty(&prev).unwrap();
    let bak_bytes = serde_json::to_vec_pretty(&older).unwrap();
    std::fs::write(dir.join("episode_history.json"), &main_bytes).unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &bak_bytes).unwrap();
    let (_sdir, sstore) = store_in("restorefailold-src");
    sstore
        .save_series(std::slice::from_ref(&series_with_episodes()))
        .unwrap();
    let mut created = backup::create(&sstore, 1000).unwrap();
    created.episode_history = None;
    block_settings(&dir);
    assert!(backup::restore(&store, &created).is_err());
    assert_eq!(
        hist_file_bytes(&dir),
        (Some(main_bytes), Some(bak_bytes)),
        "an old backup that never replaced history leaves both files alone"
    );
}

#[test]
fn remove_single_job_keeps_job_when_history_save_fails() {
    // I7: the single-job case of remove_jobs_with_history.
    let (dir, store) = store_in("removeonehistfail");
    let backend = Fake::with_torrent(Arc::new(Mutex::new(None)), vec![("ep.mkv", 1)]);
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add(
            "aa".into(),
            "Show ep".into(),
            dir.join("dl").to_string_lossy().into_owned(),
        )
        .unwrap();
    let mut history = EpisodeHistory::default();
    history.record_download(record("aa", &["S01E01"], 100));
    save_history(&store, &history);
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    let result = commands::remove_jobs_with_history(&mut engine, &store, &["aa".to_owned()], false);
    assert!(result.is_err(), "save failure is an error");
    assert_eq!(engine.jobs().len(), 1, "the job stays in the engine");
}

// N1a (fix round 4): a completion written from another thread through a
// cloned Store while a restore holds the history lock is not lost, whether
// the restore then fails (rollback) or succeeds.
fn restore_with_blocked_rest(
    store: &Store,
    newer: &EpisodeHistory,
    rest_ok: bool,
) -> (
    std::thread::JoinHandle<Result<String, String>>,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
) {
    let (inside_tx, inside_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let store2 = store.clone();
    let newer = newer.clone();
    let handle = std::thread::spawn(move || {
        let outcome = store2.restore_episode_history_with(Some(&newer), &[], move |_kept| {
            let _ = inside_tx.send(());
            let _ = release_rx.recv();
            if rest_ok {
                Ok(())
            } else {
                Err("stop".to_owned())
            }
        });
        match outcome {
            Ok(_) => Ok("ok".to_owned()),
            Err(e) => Err(e.to_string()),
        }
    });
    (handle, release_tx, inside_rx)
}

#[test]
fn completion_during_failing_restore_is_not_lost() {
    let (_dir, store) = store_in("restoreconcfail");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    save_history(&store, &prev);
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));

    let (handle, release, inside) = restore_with_blocked_rest(&store, &newer, false);
    inside.recv().unwrap();
    let store2 = store.clone();
    let completion = std::thread::spawn(move || {
        EpisodeHistory::transact_history(&store2, |h| {
            h.record_download(record("comp", &["S01E02"], 150))
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    release.send(()).unwrap();
    assert!(handle.join().unwrap().is_err());
    completion.join().unwrap().unwrap();
    let loaded = load_history(&store);
    let job_ids: Vec<&str> = loaded.records.iter().map(|r| r.job_id.as_str()).collect();
    assert!(job_ids.contains(&"prev"), "{job_ids:?}");
    assert!(
        job_ids.contains(&"comp"),
        "completion survived rollback: {job_ids:?}"
    );
    assert!(
        !job_ids.contains(&"newer"),
        "rejected history stayed out: {job_ids:?}"
    );
}

#[test]
fn completion_during_successful_restore_neither_deadlocks_nor_corrupts() {
    let (_dir, store) = store_in("restoreconcsuccess");
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    save_history(&store, &prev);
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));

    let (handle, release, inside) = restore_with_blocked_rest(&store, &newer, true);
    inside.recv().unwrap();
    let store2 = store.clone();
    let completion = std::thread::spawn(move || {
        EpisodeHistory::transact_history(&store2, |h| {
            h.record_download(record("comp", &["S01E02"], 150))
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(100));
    release.send(()).unwrap();
    assert_eq!(handle.join().unwrap().unwrap(), "ok");
    completion.join().unwrap().unwrap();
    let loaded = load_history(&store);
    let job_ids: Vec<&str> = loaded.records.iter().map(|r| r.job_id.as_str()).collect();
    assert!(job_ids.contains(&"newer"), "{job_ids:?}");
    assert!(
        job_ids.contains(&"comp"),
        "completion applied after restore: {job_ids:?}"
    );
}

// Fix round 5 (Part A): restore is all-or-nothing across every written file.
const RESTORE_FILES: [&str; 8] = [
    "episode_history.json",
    "quality_presets.json",
    "series.json",
    "settings.json",
    "rss.json",
    "rules.json",
    "picks.json",
    "tags.json",
];

type FileBytes = Vec<(String, Option<Vec<u8>>, Option<Vec<u8>>)>;

fn all_file_bytes(dir: &std::path::Path) -> FileBytes {
    RESTORE_FILES
        .iter()
        .map(|name| {
            (
                (*name).to_owned(),
                std::fs::read(dir.join(name)).ok(),
                std::fs::read(dir.join(format!("{name}.bak"))).ok(),
            )
        })
        .collect()
}

fn populate_restore_dst(dir: &std::path::Path, store: &Store) {
    let mut prev = EpisodeHistory::default();
    prev.record_download(record("prev", &["S01E01"], 100));
    let mut older = EpisodeHistory::default();
    older.record_download(record("older", &["S01E01"], 90));
    let preset = pixeltorrent::quality_presets::QualityPreset {
        id: "p1".into(),
        name: "Local".into(),
        profile: pixeltorrent::series::QualityProfile::default(),
    };
    let writes: Vec<(&str, Vec<u8>)> = vec![
        (
            "episode_history.json",
            serde_json::to_vec_pretty(&prev).unwrap(),
        ),
        (
            "episode_history.json.bak",
            serde_json::to_vec_pretty(&older).unwrap(),
        ),
        (
            "quality_presets.json",
            serde_json::to_vec_pretty(std::slice::from_ref(&preset)).unwrap(),
        ),
        (
            "quality_presets.json.bak",
            serde_json::to_vec_pretty(std::slice::from_ref(&preset)).unwrap(),
        ),
        ("series.json", b"series-main-original".to_vec()),
        ("series.json.bak", b"series-bak-original".to_vec()),
        ("settings.json", b"settings-main-original".to_vec()),
        ("settings.json.bak", b"settings-bak-original".to_vec()),
        ("rss.json", b"rss-main-original".to_vec()),
        ("rss.json.bak", b"rss-bak-original".to_vec()),
        ("rules.json", b"rules-main-original".to_vec()),
        ("rules.json.bak", b"rules-bak-original".to_vec()),
        ("picks.json", b"picks-main-original".to_vec()),
        ("picks.json.bak", b"picks-bak-original".to_vec()),
        ("tags.json", b"tags-main-original".to_vec()),
        ("tags.json.bak", b"tags-bak-original".to_vec()),
    ];
    for (name, bytes) in writes {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let _ = store;
}

fn full_backup() -> backup::Backup {
    let (_dir, src) = store_in("restoreall-src");
    src.add_feed(&pixeltorrent::store::Feed::new(
        "https://example.com/rss.xml",
        "frieren",
    ))
    .unwrap();
    src.save_rules(&[pixeltorrent::rules::DownloadRule::new("My rule")])
        .unwrap();
    src.save_series(std::slice::from_ref(&series_with_episodes()))
        .unwrap();
    let mut picks = pixeltorrent::following::Picks::new();
    picks.insert("frieren".into(), "SubsPlease".into());
    src.save_picks(&picks).unwrap();
    src.save_quality_presets(&[pixeltorrent::quality_presets::QualityPreset {
        id: "p1".into(),
        name: "Backup preset".into(),
        profile: pixeltorrent::series::QualityProfile::default(),
    }])
    .unwrap();
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    save_history(&src, &newer);
    backup::create(&src, 1000).unwrap()
}

#[test]
fn restore_failure_at_any_file_restores_every_file() {
    // For each written file in turn: block its temp write, restore fails,
    // and every file (main and .bak) is unchanged byte for byte.
    let blockers = [
        "episode_history.tmp",
        "quality_presets.tmp",
        "series.tmp",
        "settings.tmp",
        "rss.tmp",
        "rules.tmp",
        "picks.tmp",
        "tags.tmp",
    ];
    for blocker in blockers {
        let (dir, store) = store_in(&format!("restoreall-{blocker}"));
        populate_restore_dst(&dir, &store);
        let before = all_file_bytes(&dir);
        let bk = full_backup();
        std::fs::create_dir(dir.join(blocker)).unwrap();
        let result = backup::restore(&store, &bk);
        assert!(result.is_err(), "{blocker}: restore must fail");
        assert_eq!(
            all_file_bytes(&dir),
            before,
            "{blocker}: every file unchanged byte for byte"
        );
    }
}

#[test]
fn restore_history_tmp_blocked_does_not_claim_failed_rollback() {
    // task-1-fix-5 #1 for history: healthy main + different .bak, the
    // history write never lands, so put-back is a no-op and the error must
    // not claim a failed rollback.
    let (dir, store) = store_in("restorefix5hist");
    populate_restore_dst(&dir, &store);
    let before = all_file_bytes(&dir);
    let mut bk = full_backup();
    bk.episode_history = Some(EpisodeHistory::default());
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    assert_eq!(all_file_bytes(&dir), before);
    assert!(
        !err.contains("could not be put back"),
        "no false rollback failure: {err}"
    );
}

#[test]
fn restore_presets_tmp_blocked_does_not_claim_failed_rollback() {
    // task-1-fix-5 #1 for presets, same shape.
    let (dir, store) = store_in("restorefix5presets");
    populate_restore_dst(&dir, &store);
    let before = all_file_bytes(&dir);
    let bk = full_backup();
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    assert_eq!(all_file_bytes(&dir), before);
    assert!(
        !err.contains("could not be put back"),
        "no false rollback failure: {err}"
    );
}

fn damaged_copies(dir: &std::path::Path, stem: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with(&format!("{stem}.unreadable")) && name.ends_with(".json") {
            out.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn damaged_history_copies_never_overwrite_each_other() {
    // Item 1 for episode history: three incidents keep three copies; the
    // third (failing) restore reports its copy path in the error.
    let (dir, store) = store_in("restorefix3histcopies");
    let (_sdir, sstore) = store_in("restorefix3histcopies-src");
    let mut newer = EpisodeHistory::default();
    newer.record_download(record("newer", &["S01E05"], 200));
    let bk = backup_with_history(&sstore, &newer);

    for garbage in [&b"hist-damage-one"[..], b"hist-damage-two"] {
        std::fs::write(dir.join("episode_history.json"), garbage).unwrap();
        std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
        backup::restore(&store, &bk).unwrap();
    }
    std::fs::write(dir.join("episode_history.json"), b"hist-damage-three").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    // Distinct settings bytes so the put-back of the rotated .bak really
    // has work to do (incidents 1-2 left identical settings copies behind).
    std::fs::write(dir.join("settings.json"), b"settings-main-three").unwrap();
    std::fs::write(dir.join("settings.json.bak"), b"settings-bak-three").unwrap();
    std::fs::create_dir(dir.join("settings.tmp")).unwrap();
    // Also block the settings .bak put-back temp so the rollback itself
    // fails and must report this attempt's kept copy by its real path.
    std::fs::create_dir(dir.join("settings.json.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();

    let copies = damaged_copies(&dir, "episode_history");
    assert_eq!(copies.len(), 3, "{copies:?}");
    let contents: Vec<&[u8]> = copies.iter().map(|(_, b)| b.as_slice()).collect();
    assert!(contents.contains(&b"hist-damage-one".as_slice()));
    assert!(contents.contains(&b"hist-damage-two".as_slice()));
    assert!(contents.contains(&b"hist-damage-three".as_slice()));
    let third = copies
        .iter()
        .find(|(_, b)| b.as_slice() == b"hist-damage-three")
        .unwrap();
    assert!(
        err.contains(&third.0.display().to_string()),
        "error reports the real copy path: {err}"
    );

    // The next start finishes the put-back that was blocked.
    std::fs::remove_dir(dir.join("settings.tmp")).unwrap();
    std::fs::remove_dir(dir.join("settings.json.tmp")).unwrap();
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        std::fs::read(dir.join("settings.json.bak")).unwrap(),
        b"settings-bak-three"
    );

    // Identical bytes again: reuse, no fourth copy.
    std::fs::write(dir.join("episode_history.json"), b"hist-damage-one").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"garbage-bak").unwrap();
    backup::restore(&store, &bk).unwrap();
    assert_eq!(damaged_copies(&dir, "episode_history").len(), 3);
}

#[test]
fn rollback_message_lists_only_copies_from_this_attempt() {
    // Follow-up (a): an old kept preset copy sitting in the directory must
    // not be listed when this restore never reached the preset step.
    let (dir, store) = store_in("restoreoldcopy");
    populate_restore_dst(&dir, &store);
    let old_copy = dir.join("quality_presets.unreadable-123.json");
    std::fs::write(&old_copy, b"ancient-damage").unwrap();
    let bk = full_backup();
    // History step fails (its temp is blocked) and the rotated .bak cannot
    // be put back either (its temp is blocked too).
    std::fs::create_dir(dir.join("episode_history.tmp")).unwrap();
    std::fs::create_dir(dir.join("episode_history.json.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    assert!(
        err.contains("could not be put back"),
        "rollback failure reported: {err}"
    );
    assert!(
        !err.contains("quality_presets.unreadable-123.json"),
        "old copy not mentioned: {err}"
    );
    assert_eq!(std::fs::read(&old_copy).unwrap(), b"ancient-damage");
}

#[test]
fn snapshot_read_error_names_the_file() {
    // Follow-up (b): stopping before any write because a file cannot be
    // read names that file.
    let (dir, store) = store_in("restoresnapshotname");
    std::fs::create_dir(dir.join("settings.json")).unwrap();
    let hist_before = hist_file_bytes(&dir);
    let bk = full_backup();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    assert!(err.contains("settings.json"), "names the file: {err}");
    assert_eq!(hist_file_bytes(&dir), hist_before);
}

#[test]
fn restore_putback_failure_names_file_and_restores_others() {
    // task-1-fix-5 #2/#3: settings' .bak cannot be put back (its temp path
    // is blocked); every other file still is, and the error names settings.
    let (dir, store) = store_in("restorefix5partial");
    populate_restore_dst(&dir, &store);
    let before = all_file_bytes(&dir);
    let bk = full_backup();
    // Block the settings temp file and the .bak put-back temp file
    // (settings.json.tmp is the temp name for settings.json.bak).
    std::fs::create_dir(dir.join("settings.tmp")).unwrap();
    std::fs::create_dir(dir.join("settings.json.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    assert!(
        err.contains("could not be put back"),
        "rollback failure reported: {err}"
    );
    assert!(err.contains("settings"), "settings named: {err}");
    let after = all_file_bytes(&dir);
    for (name, main, bak) in &before {
        if name.starts_with("settings.") {
            continue;
        }
        let restored = after.iter().find(|(n, _, _)| n == name).unwrap();
        assert_eq!(&restored.1, main, "{name} main restored");
        assert_eq!(&restored.2, bak, "{name} bak restored");
    }
    // Settings main was never replaced (its write failed first); only its
    // .bak (rotated by the failed write) could not be put back.
    let settings = after.iter().find(|(n, _, _)| n == "settings.json").unwrap();
    assert_eq!(settings.1, before[3].1, "settings main unchanged");
}

#[test]
fn a_file_of_an_unfinished_second_attempt_does_not_prove_the_first_is_there() {
    let (dir, _store) = store_in("second-attempt-file");
    let file = dir.join("show.mkv");
    let path = file.to_string_lossy().into_owned();
    let mut done = record("job1", &["S01E03"], 100);
    done.completed_at = Some(150);
    done.location = Some(path.clone());
    done.video_files = Some(vec![path.clone()]);
    let mut again = record("job1", &["S01E04"], 200);
    again.location = Some(path);
    let first = |records: &[EpisodeRecord]| {
        let row = commands::episode_history_rows_from(records).remove(0);
        (row.presence_key, row.can_open, row.can_locate)
    };
    let key = |k: &str, open, locate| (k.to_owned(), open, locate);

    let both = [done.clone(), again.clone()];
    // Without a file there is nothing to mistake.
    assert_eq!(first(&both), key("not-found", false, true));
    std::fs::write(&file, b"partial").unwrap();
    assert_eq!(first(&both), key("unknown", false, false));
    assert_eq!(first(&both[..1]), key("found", true, false));

    let changed = |edit: fn(&mut EpisodeRecord)| {
        let mut other = again.clone();
        edit(&mut other);
        first(&[done.clone(), other])
    };
    let found = key("found", true, false);
    assert_eq!(changed(|r| r.completed_at = Some(250)), found);
    assert_eq!(changed(|r| r.location = Some("/elsewhere".into())), found);
    assert_eq!(changed(|r| r.job_id = "job2".into()), found);
    assert_eq!(changed(|r| r.series_id = "s2".into()), found);
}
