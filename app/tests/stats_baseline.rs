use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::stats::{LifetimeStats, StatsTracker};

const GB: u64 = 1_073_741_824;

fn job_with_fetched(id: &str, state: JobState, down: u64, up: u64, fetched: u64) -> Job {
    Job {
        id: id.to_owned(),
        name: id.to_owned(),
        size_bytes: 10 * GB,
        progress: 0.0,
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

fn job(id: &str, state: JobState, down: u64, up: u64) -> Job {
    job_with_fetched(id, state, down, up, down)
}

#[test]
fn bytes_already_on_disk_when_first_seen_are_not_credited() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[job_with_fetched("a", JobState::Active, 9 * GB, 0, 0)], 1);
    t.observe(
        &[
            job_with_fetched("a", JobState::Active, 9 * GB, 0, 0),
            job_with_fetched("b", JobState::Active, 4 * GB, GB, 0),
        ],
        1,
    );
    assert_eq!(t.stats().downloaded_bytes, 0);
    assert_eq!(t.stats().uploaded_bytes, 0);
    assert_eq!(t.session_bytes(), (0, 0));
    assert_eq!(t.stats().torrents_added, 1);
}

#[test]
fn restored_job_showing_9gb_after_resume_gets_no_credit() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[job_with_fetched("r", JobState::Paused, 0, 0, 0)], 1);
    t.observe(&[job_with_fetched("r", JobState::Queued, 0, 0, 0)], 1);
    t.observe(&[job_with_fetched("r", JobState::Active, 9 * GB, 0, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, 0);
    assert_eq!(t.session_bytes(), (0, 0));
    t.observe(
        &[job_with_fetched(
            "r",
            JobState::Active,
            9 * GB + 100,
            0,
            100,
        )],
        1,
    );
    assert_eq!(t.stats().downloaded_bytes, 100);
    assert_eq!(t.session_bytes(), (100, 0));
}

#[test]
fn restored_job_rechecked_before_active_gets_no_credit() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[job_with_fetched("r", JobState::Queued, 0, 0, 0)], 1);
    t.observe(
        &[job_with_fetched("r", JobState::Checking, 9 * GB, 0, 0)],
        1,
    );
    t.observe(&[job_with_fetched("r", JobState::Active, 9 * GB, 0, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, 0);
}

#[test]
fn fresh_job_downloading_1gb_is_credited() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(&[job_with_fetched("f", JobState::Queued, 0, 0, 0)], 1);
    t.observe(&[job_with_fetched("f", JobState::Active, 0, 0, 0)], 1);
    t.observe(&[job("f", JobState::Active, GB, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, GB);
    assert_eq!(t.session_bytes(), (GB, 0));
    assert_eq!(t.stats().torrents_added, 1);
}

#[test]
fn fast_fresh_completion_before_first_live_snapshot_is_credited() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(&[job("fast", JobState::Done, GB, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, GB);
    assert_eq!(t.stats().torrents_added, 1);
    assert_eq!(t.stats().torrents_completed, 1);
    assert_eq!(t.session_bytes(), (GB, 0));
}

#[test]
fn fresh_job_going_checking_straight_to_done_gets_credit_and_completion() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(&[job_with_fetched("f", JobState::Checking, 0, 0, 0)], 1);
    t.observe(&[job("f", JobState::Done, GB, 0)], 1);
    t.observe(&[job("f", JobState::Done, GB, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, GB);
    assert_eq!(t.stats().torrents_completed, 1);
}

#[test]
fn complete_import_gets_no_credit_but_later_seeding_does() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(
        &[job_with_fetched("i", JobState::Checking, 5 * GB, 0, 0)],
        1,
    );
    t.observe(
        &[job_with_fetched("i", JobState::Done, 10 * GB, 2 * GB, 0)],
        1,
    );
    assert_eq!(t.stats().downloaded_bytes, 0);
    assert_eq!(t.stats().uploaded_bytes, 0);
    assert_eq!(t.stats().torrents_completed, 0);
    t.observe(
        &[job_with_fetched(
            "i",
            JobState::Done,
            10 * GB,
            2 * GB + GB / 2,
            0,
        )],
        1,
    );
    assert_eq!(t.stats().uploaded_bytes, GB / 2);
    assert_eq!(t.stats().downloaded_bytes, 0);
}

#[test]
fn shrinking_and_rechecking_progress_never_subtracts_or_credits() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[job_with_fetched("k", JobState::Active, 5 * GB, 0, 0)], 1);
    t.observe(&[job_with_fetched("k", JobState::Active, 3 * GB, 0, 0)], 1);
    t.observe(
        &[job_with_fetched("k", JobState::Checking, 4 * GB, 0, 0)],
        1,
    );
    t.observe(&[job_with_fetched("k", JobState::Active, 3 * GB, 0, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, 0);
    t.observe(
        &[job_with_fetched("k", JobState::Active, 3 * GB + 10, 0, 10)],
        1,
    );
    assert_eq!(t.stats().downloaded_bytes, 10);
}

#[test]
fn readded_job_rebaselines_instead_of_crediting_old_bytes() {
    let mut t = StatsTracker::new(LifetimeStats::default(), 1);
    t.observe(&[], 1);
    t.observe(&[job_with_fetched("a", JobState::Active, 0, 0, 0)], 1);
    t.observe(&[job("a", JobState::Active, GB, 0)], 1);
    t.observe(&[], 1);
    t.observe(&[job_with_fetched("a", JobState::Active, GB, 0, 0)], 1);
    assert_eq!(t.stats().downloaded_bytes, GB);
    assert_eq!(t.stats().torrents_added, 2);
    t.observe(&[job_with_fetched("a", JobState::Active, GB + 5, 0, 5)], 1);
    assert_eq!(t.stats().downloaded_bytes, GB + 5);
}
