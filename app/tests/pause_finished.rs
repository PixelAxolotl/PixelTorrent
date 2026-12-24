mod common;

use common::{engine_with, fresh_dir, Fake};
use pixeltorrent::commands::{
    all_jobs_paused, status_counts, toggle_pause_all, BulkStatusCounts, StatusCounts,
};
use pixeltorrent::engine::{Engine, JobState, TorrentStats};
use pixeltorrent::quiet::{NoticeTracker, QuietPrefs};
use pixeltorrent::stats::{LifetimeStats, StatsTracker};
use std::path::Path;

fn backend(downloaded: u64) -> Fake {
    Fake {
        stats: TorrentStats {
            size_bytes: 1000,
            downloaded_bytes: downloaded,
            fetched_bytes: downloaded,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// One finished, seeding job "aa" with its completion already handled.
fn seeding(dir: &Path, max_active: u32) -> Engine<Fake> {
    let mut engine = engine_with(dir, backend(1000), max_active);
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    engine.tick_elapsed(1);
    let done = engine.take_completions();
    assert_eq!(done.len(), 1);
    engine.completion_handled(&done[0]).unwrap();
    engine
}

fn state(engine: &Engine<Fake>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .state
}

#[test]
fn pausing_a_finished_torrent_stops_seeding_and_resume_skips_the_queue() {
    let dir = fresh_dir("pause-done");
    let mut engine = seeding(&dir, 1);
    engine.pause("aa").unwrap();
    assert_eq!(state(&engine, "aa"), JobState::Paused);
    assert!(engine.running_ids().is_empty());

    // Another download takes the only slot.
    engine.add("bb".into(), "b".into(), String::new()).unwrap();
    assert_eq!(state(&engine, "bb"), JobState::Active);

    engine.resume("aa").unwrap();
    assert_eq!(state(&engine, "aa"), JobState::Done);
    assert_eq!(state(&engine, "bb"), JobState::Active);
    engine.tick_elapsed(1);
    assert!(engine.take_completions().iter().all(|c| c.id != "aa"));
}

#[test]
fn seeding_and_paused_finished_count_the_same_in_sidebar_and_statistics() {
    let dir = fresh_dir("status-counts-engine");
    let mut engine = seeding(&dir, 5);
    let groups = |engine: &Engine<Fake>| {
        let jobs = engine.jobs();
        let counts = status_counts(&jobs);
        let tracker = StatsTracker::new(LifetimeStats::default(), 1);
        let lines = pixeltorrent::stats::detail_lines(&tracker, &jobs, None);
        let value = |label: &str| {
            lines
                .iter()
                .find(|l| l.label == label)
                .map(|l| l.value.parse::<usize>().unwrap())
                .unwrap()
        };
        assert_eq!(value("Seeding"), counts.seeding);
        assert_eq!(value("Finished"), counts.finished);
        (counts.seeding, counts.finished)
    };
    assert_eq!(groups(&engine), (1, 0), "a seeding Done job is Seeding");
    engine.pause("aa").unwrap();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
    assert_eq!(engine.jobs()[0].progress, 100.0);
    assert_eq!(groups(&engine), (0, 1), "a finished paused job is Finished");
}

#[test]
fn paused_finished_torrent_is_still_paused_and_finished_after_restart() {
    let dir = fresh_dir("pause-done-restart");
    let mut engine = seeding(&dir, 5);
    engine.pause("aa").unwrap();
    engine.save_all().unwrap();
    drop(engine);

    let mut engine = engine_with(&dir, backend(1000), 1);
    engine.add("bb".into(), "b".into(), String::new()).unwrap();
    engine.load_resumes().unwrap();
    let job = engine.jobs().into_iter().find(|j| j.id == "aa").unwrap();
    assert_eq!(job.state, JobState::Paused);
    assert_eq!(job.progress, 100.0);
    engine.save_all().unwrap();

    // Not open yet, so it takes its turn in the queue like any other.
    engine.resume("aa").unwrap();
    assert_eq!(state(&engine, "aa"), JobState::Queued);
    engine.pause("bb").unwrap();
    engine.tick_elapsed(1);
    assert_eq!(state(&engine, "aa"), JobState::Done);
    assert!(engine.take_completions().iter().all(|c| c.id != "aa"));
}

/// The same round trip against the real backend, offline, over files on disk.
#[test]
fn real_backend_keeps_a_paused_torrent_finished_and_seeds_it_again() {
    use pixeltorrent::engine::{AddOptions, EngineCaps};
    use pixeltorrent::peersession::{PeerSession, Source};
    use pixeltorrent::store::{ContentLayout, Store};

    let base = fresh_dir("pause-done-real");
    let save = base.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("x.bin"), common::pattern(40_000, 3)).unwrap();
    let bytes = common::make_torrent(&save.join("x.bin"));
    let id = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    let open = |session: &str| {
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        let backend = PeerSession::new_ephemeral(base.join(session)).unwrap();
        Engine::new(backend, Store::open(base.join("data")).unwrap(), caps)
    };
    // Ticks until the job reads `want` at 100%.
    let settle = |engine: &mut Engine<PeerSession>, want: JobState| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            engine.tick_elapsed(1);
            let job = engine.jobs().pop().unwrap();
            if job.state == want && job.progress >= 100.0 {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "stuck at {job:?}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };

    let mut engine = open("first");
    engine
        .backend()
        .remember_source(&id, Source::TorrentBytes { bytes });
    let opts = AddOptions {
        layout: ContentLayout::NoSubfolder,
        ..Default::default()
    };
    let dir = save.to_string_lossy().into_owned();
    engine
        .add_with_options(id.clone(), "x.bin".into(), dir, opts)
        .unwrap();
    settle(&mut engine, JobState::Done);
    engine.pause(&id).unwrap();
    settle(&mut engine, JobState::Paused);
    engine.resume(&id).unwrap();
    settle(&mut engine, JobState::Done);
    engine.pause(&id).unwrap();
    drop(engine);

    let mut engine = open("second");
    engine.load_resumes().unwrap();
    let job = engine.jobs().pop().unwrap();
    assert_eq!((job.state, job.progress), (JobState::Paused, 100.0));
    engine.resume(&id).unwrap();
    settle(&mut engine, JobState::Done);
    assert!(engine.take_completions().iter().all(|c| c.history_only));
}

#[test]
fn force_start_on_a_paused_finished_torrent_seeds_again() {
    let dir = fresh_dir("pause-done-force");
    let mut engine = seeding(&dir, 5);
    engine.pause("aa").unwrap();
    engine.force_start("aa").unwrap();
    assert_eq!(state(&engine, "aa"), JobState::Done);
}

#[test]
fn a_paused_finished_torrent_is_not_unfinished_work() {
    let dir = fresh_dir("pause-done-counts");
    let mut engine = seeding(&dir, 5);
    engine.pause("aa").unwrap();
    let jobs = engine.jobs();
    assert!(!all_jobs_paused(&jobs));
    assert_eq!(
        status_counts(&jobs),
        StatusCounts {
            all: 1,
            finished: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        pixeltorrent::commands::bulk_status_counts(&jobs, &["aa".into()]),
        BulkStatusCounts {
            total: 1,
            startable: 1,
            stoppable: 0
        }
    );
    // "Pause all" has nothing to resume here and must not restart seeding.
    toggle_pause_all(&mut engine).unwrap();
    assert_eq!(state(&engine, "aa"), JobState::Paused);
}

#[test]
fn resuming_seeding_is_not_a_second_completion_in_notices_or_stats() {
    let dir = fresh_dir("pause-done-notice");
    let mut engine = seeding(&dir, 5);
    let prefs = QuietPrefs {
        notify_complete: true,
        ..Default::default()
    };
    let mut notices = NoticeTracker::default();
    let mut stats = StatsTracker::new(Default::default(), 1);
    let mut observe = |engine: &Engine<Fake>, job_state: Option<JobState>| {
        let mut jobs = engine.jobs();
        if let Some(s) = job_state {
            jobs[0].state = s;
        }
        stats.observe(&jobs, 1);
        (
            notices.observe(&jobs, &prefs, &|_| Vec::new()).len(),
            stats.stats().torrents_completed,
        )
    };
    let (_, completed) = observe(&engine, None);
    engine.pause("aa").unwrap();
    observe(&engine, None);
    // After a restart the files are checked before the job is Done again.
    observe(&engine, Some(JobState::Checking));
    engine.resume("aa").unwrap();
    assert_eq!(observe(&engine, None), (0, completed));
}
