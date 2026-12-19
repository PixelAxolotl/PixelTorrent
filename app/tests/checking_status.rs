use pixeltorrent::commands::{query_jobs, status_counts, SortField, StatusFilter};
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, Job, JobState, TorrentStats};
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
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct FakeBackend {
    checking: bool,
    next: usize,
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
        self.checking
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats {
            size_bytes: 1000,
            downloaded_bytes: 250,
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
    let backend = FakeBackend { checking, next: 0 };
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
            counts.attention
        ),
        (5, 3, 1, 1)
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
