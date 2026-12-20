use pixeltorrent::commands::{
    dropped_torrent, query_jobs, save_ui_prefs, status_counts, SortField, StatusFilter,
};
use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::store::{Store, UiPrefs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-ui-test-{}-{}",
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn job(id: &str, name: &str, state: JobState) -> Job {
    Job {
        id: id.to_owned(),
        name: name.to_owned(),
        size_bytes: 1_000,
        progress: 50.0,
        down_speed: 10,
        up_speed: 2,
        peers: 1,
        eta_secs: Some(60),
        state,
        error: None,
        uploaded_total: 0,
        downloaded_bytes: 500,
        fetched_bytes: 0,
        ratio: 0.0,
        added_at: 0,
    }
}

#[test]
fn ui_prefs_default_to_compact_with_reference_columns() {
    let prefs = UiPrefs::default();
    assert!(prefs.compact_view);
    assert_eq!(prefs.status_filter, "all");
    assert_eq!(prefs.sort_by, "queue");
    assert!(prefs.show_status);
    assert!(prefs.show_progress);
    assert!(prefs.show_down);
    assert!(prefs.show_up);
    assert!(prefs.show_eta);
    assert!(prefs.show_ratio);
    assert!(prefs.show_added);
    assert!(!prefs.show_size);
    assert!(!prefs.show_peers);
}

#[test]
fn ui_prefs_round_trip_through_settings() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let prefs = UiPrefs {
        compact_view: false,
        status_filter: "active".into(),
        sort_by: "down".into(),
        sort_desc: true,
        show_peers: true,
        show_size: true,
        ..Default::default()
    };
    save_ui_prefs(&store, prefs.clone()).unwrap();
    assert_eq!(store.load_settings().unwrap().ui, prefs);
    // Unrelated settings keys remain intact when only prefs are saved.
    let mut settings = store.load_settings().unwrap();
    settings.poll_secs = 3600;
    settings.save_path = dir.join("downloads").to_string_lossy().into_owned();
    pixeltorrent::commands::save_settings(&store, &settings).unwrap();
    assert_eq!(store.load_settings().unwrap().ui, prefs);
}

#[test]
fn old_settings_without_ui_prefs_use_compact_defaults() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"x","poll_secs":300}"#,
    )
    .unwrap();
    assert_eq!(store.load_settings().unwrap().ui, UiPrefs::default());
}

#[test]
fn status_counts_cover_every_state() {
    let jobs = vec![
        job("a", "Alpha", JobState::Active),
        job("b", "Beta", JobState::Queued),
        job("c", "Gamma", JobState::Paused),
        job("d", "Delta", JobState::Done),
        job("e", "Epsilon", JobState::Error),
        job("f", "Zeta", JobState::Active),
    ];
    let c = status_counts(&jobs);
    assert_eq!(
        (c.all, c.downloading, c.seeding, c.finished, c.attention),
        (6, 4, 1, 0, 1)
    );
}

#[test]
fn queue_sort_keeps_manual_order_and_reverses_on_desc() {
    let jobs = vec![
        job("a", "Zeta", JobState::Active),
        job("b", "Alpha", JobState::Active),
        job("c", "Middle", JobState::Active),
    ];
    let asc: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Queue, false)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(asc, ["a", "b", "c"]);
    let desc: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Queue, true)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(desc, ["c", "b", "a"]);
}

#[test]
fn name_sort_is_case_insensitive_and_eta_none_sinks() {
    let jobs = vec![
        job("a", "beta", JobState::Active),
        job("b", "Alpha", JobState::Active),
        job("c", "gamma", JobState::Active),
    ];
    let names: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Name, false)
        .into_iter()
        .map(|j| j.name)
        .collect();
    assert_eq!(names, ["Alpha", "beta", "gamma"]);

    let mut no_eta = job("d", "NoEta", JobState::Paused);
    no_eta.eta_secs = None;
    let mut quick = job("e", "Quick", JobState::Active);
    quick.eta_secs = Some(5);
    let mut slow = job("f", "Slow", JobState::Active);
    slow.eta_secs = Some(500);
    let mut list = vec![no_eta, quick, slow];
    let ids = |desc: bool| -> Vec<String> {
        query_jobs(&list, "", StatusFilter::All, SortField::Eta, desc)
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    assert_eq!(ids(false), ["e", "f", "d"]);
    assert_eq!(ids(true), ["f", "e", "d"]);
    list.clear();
}

#[test]
fn text_filter_combines_with_status_and_numeric_sorts() {
    let mut a = job("a", "Ubuntu ISO", JobState::Active);
    a.down_speed = 100;
    a.ratio = 0.2;
    let mut b = job("b", "Ubuntu Archive", JobState::Paused);
    b.down_speed = 500;
    let mut c = job("c", "Debian ISO", JobState::Active);
    c.down_speed = 300;
    let jobs = vec![a, b, c];

    let active: Vec<String> = query_jobs(
        &jobs,
        "ubuntu",
        StatusFilter::Downloading,
        SortField::DownSpeed,
        true,
    )
    .into_iter()
    .map(|j| j.id)
    .collect();
    // A paused, unfinished job still counts as downloading.
    assert_eq!(active, ["b", "a"]);

    let all_ubuntu: Vec<String> = query_jobs(
        &jobs,
        "ubuntu",
        StatusFilter::All,
        SortField::DownSpeed,
        true,
    )
    .into_iter()
    .map(|j| j.id)
    .collect();
    assert_eq!(all_ubuntu, ["b", "a"]);

    let ratios: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Ratio, true)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(ratios.first().map(String::as_str), Some("a"));
    assert_eq!(ratios.last().map(String::as_str), Some("b"));
}

#[test]
fn every_job_lands_in_one_sidebar_group() {
    let mut complete = job("a", "Alpha", JobState::Paused);
    complete.progress = 100.0;
    let mut partial = job("b", "Beta", JobState::Paused);
    partial.progress = 40.0;
    assert_eq!(StatusFilter::of(&complete), StatusFilter::Finished);
    assert_eq!(StatusFilter::of(&partial), StatusFilter::Downloading);
    assert_eq!(
        StatusFilter::of(&job("c", "Gamma", JobState::Done)),
        StatusFilter::Seeding
    );
    assert_eq!(
        StatusFilter::of(&job("d", "Delta", JobState::Error)),
        StatusFilter::Attention
    );
    for key in ["all", "downloading", "seeding", "finished", "attention"] {
        assert_eq!(StatusFilter::from_key(key).as_key(), key);
    }
}

#[test]
fn only_existing_torrent_files_are_accepted_when_dropped() {
    let dir = fresh_dir();
    let torrent = dir.join("Show.TORRENT");
    let other = dir.join("notes.txt");
    std::fs::write(&torrent, b"d").unwrap();
    std::fs::write(&other, b"x").unwrap();
    assert_eq!(
        dropped_torrent(&torrent),
        Some(torrent.to_string_lossy().into_owned())
    );
    assert_eq!(dropped_torrent(&other), None);
    assert_eq!(dropped_torrent(&dir.join("missing.torrent")), None);
}
