use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::stats::{self, LifetimeStats, StatsTracker};
use pixeltorrent::store::Store;

fn job(id: &str, state: JobState, down: u64, up: u64) -> Job {
    job_with_fetched(id, state, down, up, down)
}

fn job_with_fetched(id: &str, state: JobState, down: u64, up: u64, fetched: u64) -> Job {
    Job {
        id: id.to_owned(),
        name: id.to_owned(),
        size_bytes: 1_000,
        progress: down as f32 / 10.0,
        down_speed: 0,
        up_speed: 0,
        peers: 0,
        eta_secs: None,
        state,
        error: None,
        uploaded_total: up,
        downloaded_bytes: down,
        fetched_bytes: fetched,
        ratio: 0.0,
        added_at: 0,
        stalled: None,
        priority: Default::default(),
    }
}

#[test]
fn first_snapshot_is_baseline_and_later_growth_counts() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1_000);
    t.observe(&[job("a", JobState::Active, 400, 900)], 1);
    assert_eq!(t.stats().downloaded_bytes, 0);
    assert_eq!(t.stats().uploaded_bytes, 0);
    t.observe(&[job("a", JobState::Active, 500, 950)], 1);
    assert_eq!(t.stats().downloaded_bytes, 100);
    assert_eq!(t.stats().uploaded_bytes, 50);
    assert_eq!(t.stats().ratio(), Some(0.5));
    assert_eq!(t.stats().run_secs, 2);
}

#[test]
fn new_torrent_counts_from_zero_and_completion_once() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(&[job("b", JobState::Active, 0, 0)], 1);
    assert_eq!(t.stats().torrents_added, 1);
    t.observe(&[job("b", JobState::Active, 300, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, 300);
    t.observe(&[job("b", JobState::Done, 1_000, 40)], 1);
    t.observe(&[job("b", JobState::Done, 1_000, 40)], 1);
    assert_eq!(t.stats().torrents_completed, 1);
    assert_eq!(t.stats().downloaded_bytes, 1_000);
    assert_eq!(t.stats().uploaded_bytes, 40);
}

#[test]
fn removed_torrent_keeps_its_totals_and_counters_never_go_backwards() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[job("a", JobState::Active, 100, 100)], 1);
    t.observe(&[job("a", JobState::Active, 200, 300)], 1);
    t.observe(&[], 1);
    assert_eq!(t.stats().uploaded_bytes, 200);
    // Re-added after removal: its 50 bytes already on disk came from earlier.
    t.observe(&[job_with_fetched("a", JobState::Active, 50, 0, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, 100);
    assert_eq!(t.stats().torrents_added, 1);
}

#[test]
fn launch_count_and_first_run_survive_a_roundtrip() {
    let dir = std::env::temp_dir().join(format!("pt-stats-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.load_stats().unwrap(), LifetimeStats::default());
    let mut t = StatsTracker::new(store.load_stats().unwrap(), 5_000);
    t.observe(&[job("a", JobState::Active, 0, 0)], 1);
    t.observe(&[job("a", JobState::Active, 10, 20)], 4);
    store.save_stats(t.stats()).unwrap();
    let t2 = StatsTracker::new(store.load_stats().unwrap(), 9_000);
    assert_eq!(t2.stats().launches, 2);
    assert_eq!(t2.stats().first_run_at, 5_000);
    assert_eq!(t2.stats().uploaded_bytes, 20);
    assert_eq!(t2.stats().run_secs, 5);
    // A damaged main file falls back to the previous save.
    store.save_stats(t2.stats()).unwrap();
    std::fs::write(dir.join("stats.json"), b"{broken").unwrap();
    assert_eq!(store.load_stats().unwrap().launches, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn formatting_helpers() {
    assert_eq!(stats::fmt_bytes(0), "0 B");
    assert_eq!(stats::fmt_bytes(1_536), "1.5 KiB");
    assert_eq!(stats::fmt_bytes(1_048_576), "1.0 MiB");
    assert_eq!(stats::fmt_bytes(5 * 1_073_741_824), "5.0 GiB");
    assert_eq!(stats::fmt_duration(59), "59s");
    assert_eq!(stats::fmt_duration(3_900), "1h 05m");
    assert_eq!(stats::fmt_duration(90_000), "1d 1h");
    assert_eq!(stats::fmt_ratio(None), "-");
    assert_eq!(stats::fmt_date(0), "-");
    assert_eq!(stats::fmt_date(1_700_000_000), "2023-11-14");
}

#[test]
fn statistics_counts_use_the_same_groups_as_the_sidebar() {
    use pixeltorrent::commands::{status_counts, StatusFilter};
    let job = |id: &str, state: JobState, progress: f32| {
        let mut j = job(id, state, 100, 0);
        j.progress = progress;
        j
    };
    let jobs = vec![
        job("active", JobState::Active, 40.0),
        job("paused", JobState::Paused, 40.0),
        job("seeding", JobState::Active, 100.0),
        job("done", JobState::Done, 100.0),
        job("paused-done", JobState::Paused, 100.0),
    ];
    let counts = status_counts(&jobs);
    let t = StatsTracker::new(LifetimeStats::default(), 1);
    let lines = stats::detail_lines(&t, &jobs, None);
    let value = |label: &str| {
        lines
            .iter()
            .find(|l| l.label == label)
            .map(|l| l.value.parse::<usize>().unwrap())
            .unwrap()
    };
    assert_eq!(value("Downloading"), counts.downloading);
    assert_eq!(value("Paused"), counts.paused);
    assert_eq!(value("Seeding"), counts.seeding);
    assert_eq!(value("Finished"), counts.finished);
    assert_eq!(
        counts.downloading + counts.paused + counts.seeding + counts.finished,
        jobs.len()
    );
    assert_eq!(value("Seeding"), 2);
    assert_eq!(value("Finished"), 1);
    assert_eq!(StatusFilter::of(&jobs[2]), StatusFilter::Seeding);
    assert_eq!(StatusFilter::of(&jobs[3]), StatusFilter::Seeding);
    assert_eq!(StatusFilter::of(&jobs[4]), StatusFilter::Finished);
}

#[cfg(windows)]
#[test]
fn disk_space_reports_for_an_existing_and_a_missing_folder() {
    let tmp = std::env::temp_dir();
    let (free, total) = stats::disk_space(&tmp).expect("temp dir volume");
    assert!(total > 0 && free <= total);
    assert!(stats::disk_space(&tmp.join("pt-no-such-dir").join("x")).is_some());
}

/// A round takes a little over a second. Whole seconds alone would lose the
/// rest every time.
#[test]
fn seconds_between_rounds_add_up() {
    use pixeltorrent::engine::whole_secs_since;
    use std::time::{Duration, Instant};
    let start = Instant::now();
    let mut last = None;
    assert_eq!(whole_secs_since(&mut last, start), 0);
    let counted: u64 = (1..=100)
        .map(|round| whole_secs_since(&mut last, start + Duration::from_millis(1090 * round)))
        .sum();
    assert_eq!(counted, 109);
    assert_eq!(
        whole_secs_since(&mut last, start),
        0,
        "a clock never goes back"
    );
}
