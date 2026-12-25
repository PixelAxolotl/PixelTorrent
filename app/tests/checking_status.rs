#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    bulk_status_counts, pause_jobs, query_jobs, remove_job, resume_jobs, status_counts,
    toggle_pause_all, SortField, StatusFilter,
};
use pixeltorrent::engine::{
    Backend, Engine, EngineCaps, EngineError, Job, JobState, Snapshot, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-checking-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeBackend {
    checking: bool,
    next: usize,
    /// Every byte was looked at, and the check ends between two calls.
    ends_between: bool,
}

impl Backend for FakeBackend {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let h = self.next;
        self.next += 1;
        Ok(h)
    }

    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }

    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}

    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}

    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        None
    }

    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_only_files(&mut self, _handle: &usize, _only: &HashSet<usize>) {}

    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn is_checking(&self, _handle: &usize) -> bool {
        self.checking && !self.ends_between
    }

    fn snapshot(&self, handle: &usize) -> Snapshot {
        Snapshot {
            stats: self.stats(handle),
            checking: self.checking,
            progress: Vec::new(),
        }
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats {
            size_bytes: 1000,
            downloaded_bytes: if self.ends_between { 1000 } else { 250 },
            down_speed: 0,
            up_speed: 0,
            peers: 0,
            ..Default::default()
        }
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

fn engine_with(checking: bool) -> Engine<FakeBackend> {
    let dir = fresh_dir();
    let backend = FakeBackend {
        checking,
        ..Default::default()
    };
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps);
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine.tick();
    engine
}

#[test]
fn active_job_reports_checking_while_backend_hash_checks() {
    let engine = engine_with(true);
    let jobs = engine.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Checking);
    // Check progress still flows through while verifying.
    assert_eq!(jobs[0].progress, 25.0);
}

#[test]
fn checking_clears_back_to_active_when_verify_finishes() {
    let mut engine = engine_with(true);
    assert_eq!(engine.jobs()[0].state, JobState::Checking);
    engine.backend_mut().checking = false;
    assert_eq!(engine.jobs()[0].state, JobState::Active);
}

#[test]
fn bytes_that_were_looked_at_do_not_finish_a_torrent() {
    let mut engine = engine_with(true);
    engine.backend_mut().ends_between = true;
    engine.tick();
    assert!(engine.take_completions().is_empty());
    assert_eq!(engine.jobs()[0].state, JobState::Checking);
    // The check found a quarter; the last look was still from during it.
    engine.backend_mut().checking = false;
    engine.backend_mut().ends_between = false;
    let job = &engine.jobs()[0];
    assert_eq!((job.state, job.progress), (JobState::Active, 25.0));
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
        stalled: None,
        priority: Default::default(),
    }
}

#[test]
fn toggle_pause_all_pauses_checking_jobs() {
    let mut engine = engine_with(true);
    assert_eq!(engine.jobs()[0].state, JobState::Checking);
    toggle_pause_all(&mut engine).unwrap();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
    // With nothing left running, the next toggle resumes it.
    toggle_pause_all(&mut engine).unwrap();
    assert_ne!(engine.jobs()[0].state, JobState::Paused);
}

#[test]
fn bulk_counts_include_checking() {
    let jobs = vec![
        job("a", "Active", JobState::Active),
        job("b", "Paused", JobState::Paused),
        job("c", "Checking", JobState::Checking),
        job("d", "Error", JobState::Error),
        job("e", "Queued", JobState::Queued),
        job("f", "Done", JobState::Done),
    ];
    let ids: Vec<String> = ["a", "b", "c", "d", "e", "f", "missing"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let counts = bulk_status_counts(&jobs, &ids);
    assert_eq!(
        (counts.total, counts.startable, counts.stoppable),
        (6, 2, 3)
    );
}

#[test]
fn bulk_operations_continue_after_failure_and_multi_remove() {
    let dir = fresh_dir();
    let backend = FakeBackend {
        checking: false,
        ..Default::default()
    };
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps);
    for id in ["aa", "bb", "cc"] {
        engine.add(id.into(), id.to_owned(), String::new()).unwrap();
    }
    engine.tick();
    assert_eq!(engine.jobs().len(), 3);

    let pause_ids = vec!["aa".to_owned(), "missing".to_owned(), "bb".to_owned()];
    let paused = pause_jobs(&mut engine, &pause_ids);
    assert_eq!(paused.changed, 2);
    assert_eq!(paused.errors.len(), 1);
    let states: Vec<JobState> = engine.jobs().iter().map(|j| j.state).collect();
    assert_eq!(
        states,
        [JobState::Paused, JobState::Paused, JobState::Active]
    );

    let resume_ids = vec!["aa".to_owned(), "missing".to_owned()];
    let resumed = resume_jobs(&mut engine, &resume_ids);
    assert_eq!(resumed.changed, 1);
    assert_eq!(resumed.errors.len(), 1);
    assert_ne!(engine.jobs()[0].state, JobState::Paused);
    assert_eq!(engine.jobs()[1].state, JobState::Paused);

    let remove_ids = vec!["aa".to_owned(), "missing".to_owned(), "bb".to_owned()];
    let mut removed = 0;
    let mut remove_errors = 0;
    for id in &remove_ids {
        match remove_job(&mut engine, id, false) {
            Ok(()) => removed += 1,
            Err(_) => remove_errors += 1,
        }
    }
    assert_eq!(removed, 2);
    assert_eq!(remove_errors, 1);
    assert_eq!(engine.jobs().len(), 1);
    assert_eq!(engine.jobs()[0].id, "cc");
}

#[test]
fn checking_counts_filters_and_sorts_with_other_states() {
    let jobs = vec![
        job("a", "Alpha", JobState::Active),
        job("b", "Beta", JobState::Checking),
        job("c", "Gamma", JobState::Queued),
        job("d", "Delta", JobState::Done),
        job("e", "Epsilon", JobState::Error),
    ];
    let counts = status_counts(&jobs);
    assert_eq!(
        (
            counts.all,
            counts.downloading,
            counts.seeding,
            counts.finished,
            counts.attention
        ),
        (5, 3, 1, 0, 1)
    );
    let only: Vec<String> = query_jobs(
        &jobs,
        "",
        StatusFilter::Downloading,
        SortField::Queue,
        false,
    )
    .into_iter()
    .map(|j| j.id)
    .collect();
    assert_eq!(only, ["a", "b", "c"]);
    // Older settings saved one key per state.
    assert_eq!(StatusFilter::from_key("checking").as_key(), "downloading");
    let ordered: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Status, false)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(ordered, ["a", "b", "c", "e", "d"]);
}
