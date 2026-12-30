#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{
    AddOptions, AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::{ContentLayout, Settings, Store};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-engine-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeBackend {
    next: usize,
    pub limits: HashMap<usize, u32>,
    pub paused: HashSet<usize>,
    pub removed: Vec<usize>,
    pub resumed: Vec<usize>,
    pub restored: Vec<(String, Vec<u8>)>,
    pub only_calls: Vec<(usize, HashSet<usize>)>,
    pub only: Option<Vec<usize>>,
    pub prio_calls: Vec<(usize, Vec<usize>)>,
    pub prio: Option<Vec<usize>>,
    pub stats: TorrentStats,
    pub sources: HashMap<String, Vec<u8>>,
    pub specs: Vec<(String, AddSpec)>,
    pub not_ready: HashSet<String>,
    /// What the torrent lists; empty means its metadata is not known.
    files: Vec<ListedFile>,
    checking: std::sync::Arc<std::sync::atomic::AtomicBool>,
    fail_add: bool,
    fail_pause: bool,
    fail_remove: bool,
}

fn listed(path: &str) -> Vec<ListedFile> {
    vec![ListedFile {
        index: 0,
        path: path.to_owned(),
        len: 4,
    }]
}

impl FakeBackend {
    fn with_peers(peers: u32) -> Self {
        Self {
            stats: TorrentStats {
                size_bytes: 1000,
                downloaded_bytes: 0,
                down_speed: 100,
                up_speed: 10,
                peers,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

impl Backend for FakeBackend {
    type Handle = usize;

    fn configure_add(&mut self, infohash: &str, spec: &AddSpec) {
        self.specs.push((infohash.to_owned(), spec.clone()));
    }

    fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        // Interior state is not tracked here; covered via commands tests.
        let _ = (down_kbps, up_kbps);
    }

    fn add_torrent(&mut self, infohash: &str) -> Result<usize, EngineError> {
        if self.fail_add {
            return Err(EngineError::Backend("boom".to_owned()));
        }
        if self.not_ready.contains(infohash) {
            return Err(EngineError::NotReady(infohash.to_owned()));
        }
        let h = self.next;
        self.next += 1;
        Ok(h)
    }

    fn restore_torrent(&mut self, infohash: &str, resume: &[u8]) -> Result<usize, EngineError> {
        self.restored.push((infohash.to_owned(), resume.to_owned()));
        self.add_torrent(infohash)
    }

    fn pause_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        if self.fail_pause {
            return Err(EngineError::Backend("boom".to_owned()));
        }
        self.paused.insert(*handle);
        Ok(())
    }

    fn resume_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.resumed.push(*handle);
        self.paused.remove(handle);
        Ok(())
    }

    fn remove_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        if self.fail_remove {
            return Err(EngineError::Backend("boom".to_owned()));
        }
        self.removed.push(*handle);
        Ok(())
    }

    fn set_peer_limit(&mut self, handle: &usize, limit: u32) {
        self.limits.insert(*handle, limit);
    }

    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}

    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
    }

    fn is_checking(&self, _handle: &usize) -> bool {
        self.checking.load(Ordering::SeqCst)
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        (!self.files.is_empty()).then(|| self.files.clone())
    }

    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        self.only.clone()
    }

    fn set_only_files(&mut self, handle: &usize, only: &HashSet<usize>) {
        self.only_calls.push((*handle, only.clone()));
    }
    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        self.prio.clone()
    }

    fn set_file_priorities(&mut self, handle: &usize, order: &[usize]) {
        self.prio_calls.push((*handle, order.to_vec()));
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        self.stats.clone()
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

fn caps(per_torrent: u32, total: u32, max_active: u32) -> EngineCaps {
    EngineCaps {
        per_torrent,
        total,
        max_active,
    }
}

fn engine_in(dir: &PathBuf, caps: EngineCaps, backend: FakeBackend) -> Engine<FakeBackend> {
    Engine::new(backend, Store::open(dir).unwrap(), caps)
}

fn state_of<E: Backend>(engine: &Engine<E>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .state
}

#[test]
fn per_torrent_cap_enforced() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(10, 1000, 5), FakeBackend::with_peers(50));
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine.tick();
    let limits: Vec<u32> = engine.backend().limits.values().copied().collect();
    assert_eq!(limits, vec![10]);
}

#[test]
fn total_cap_enforced_across_jobs() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(50));
    for (i, id) in ["aa", "bb", "cc", "dd", "ee"].iter().enumerate() {
        engine
            .add((*id).into(), format!("job{i}"), String::new())
            .unwrap();
    }
    engine.tick();
    let mut limits: Vec<u32> = engine.backend().limits.values().copied().collect();
    limits.sort_unstable();
    assert_eq!(limits, vec![40, 40, 40, 40, 40]);
    assert!(limits.iter().sum::<u32>() <= 200);
}

#[test]
fn queue_is_fifo_and_pause_frees_slot() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 1), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "b".to_owned(), String::new())
        .unwrap();
    engine
        .add("cc".into(), "c".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert_eq!(state_of(&engine, "cc"), JobState::Queued);
    engine.pause("aa").unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Paused);
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
    assert_eq!(state_of(&engine, "cc"), JobState::Queued);
    engine.resume("aa").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
    assert_eq!(state_of(&engine, "aa"), JobState::Queued);
    assert_eq!(state_of(&engine, "cc"), JobState::Queued);
}

#[test]
fn resume_saves_and_reloads_across_instances() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "show".to_owned(), String::new())
        .unwrap();
    engine.tick();
    engine.pause("aa").unwrap();
    drop(engine);
    let mut engine2 = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine2.load_resumes().unwrap();
    let jobs = engine2.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "show");
    // A paused job comes back paused and does not touch the backend until
    // resumed.
    engine2.tick();
    assert_eq!(state_of(&engine2, "aa"), JobState::Paused);
    assert!(engine2.backend().restored.is_empty());
    engine2.resume("aa").unwrap();
    assert_eq!(state_of(&engine2, "aa"), JobState::Active);
    assert_eq!(engine2.backend().restored.len(), 1);
    assert_eq!(engine2.backend().restored[0].0, "aa");
}

#[test]
fn resume_restores_selected_files_and_priorities() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine
        .add_with_options(
            "aa".into(),
            "show".to_owned(),
            String::new(),
            AddOptions {
                only_files: Some([0usize, 2].into_iter().collect()),
                priorities: Some(vec![2, 0]),
                ..Default::default()
            },
        )
        .unwrap();
    engine.tick();
    // Change the selection after admission: the live selection is saved too.
    engine
        .set_only_files("aa", [1usize].into_iter().collect())
        .unwrap();
    // The live backend reports the applied order, which is what gets saved.
    engine.backend_mut().prio = Some(vec![2, 0]);
    engine.save_all().unwrap();
    drop(engine);
    let mut engine2 = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine2.load_resumes().unwrap();
    engine2.tick();
    assert_eq!(state_of(&engine2, "aa"), JobState::Active);
    assert_eq!(
        engine2.backend().only_calls.last().unwrap().1,
        [1usize].into_iter().collect()
    );
    assert_eq!(engine2.backend().prio_calls.last().unwrap().1, vec![2, 0]);
}

#[test]
fn corrupt_resume_is_an_error_job_and_other_jobs_still_load() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "good".to_owned(), String::new())
        .unwrap();
    engine.save_all().unwrap();
    drop(engine);
    // A corrupt resume without a backup: must not hide the good job.
    std::fs::write(dir.join("resumes").join("bb.json"), b"{ not json").unwrap();
    let mut engine2 = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    let warnings = engine2.load_resumes().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].starts_with("bb:"),
        "warning names the job: {warnings:?}"
    );
    let jobs = engine2.jobs();
    assert_eq!(jobs.len(), 2);
    let good = jobs.iter().find(|j| j.id == "aa").unwrap();
    assert_eq!(good.name, "good");
    assert_eq!(good.state, JobState::Active);
    let bad = jobs.iter().find(|j| j.id == "bb").unwrap();
    assert_eq!(bad.state, JobState::Error);
    assert!(bad.error.as_deref().unwrap().contains("unreadable resume"));
    // Saving keeps going past the broken job and preserves the whole order.
    engine2.save_all().unwrap();
    let queue = Store::open(&dir).unwrap().load_queue().unwrap();
    assert_eq!(queue, vec!["aa".to_owned(), "bb".to_owned()]);
}

#[test]
fn error_job_retries_on_resume() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 1), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "two".to_owned(), String::new())
        .unwrap();
    // Simulate an admission failure after which the job sits in Error.
    engine.mark_error("bb", "metadata fetch failed: timed out".into());
    assert_eq!(state_of(&engine, "bb"), JobState::Error);
    assert!(engine.jobs()[1].error.is_some());
    // Resume clears the error and re-queues it.
    engine.resume("bb").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert!(engine.jobs()[1].error.is_none());
    // When a slot frees up the retried job is admitted.
    engine.pause("aa").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
}

#[test]
fn duplicate_add_rejected() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    assert!(matches!(
        engine.add("aa".into(), "a".into(), String::new()),
        Err(EngineError::Duplicate(_))
    ));
}

#[test]
fn remove_honours_delete_flag_and_guards_traversal() {
    let dir = fresh_dir();
    let settings = Settings {
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings).unwrap();
    let backend = FakeBackend {
        files: listed("f.bin"),
        ..FakeBackend::with_peers(5)
    };
    let mut engine = Engine::new(backend, store, caps(50, 200, 5));

    let data_dir = dir.join("downloads").join("MyShow");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("f.bin"), b"x").unwrap();
    engine
        .add("aa".into(), "MyShow".to_owned(), String::new())
        .unwrap();
    engine.remove("aa", true).unwrap();
    assert!(!data_dir.exists());
    assert!(store_load_resume_missing(&dir, "aa"));

    let evil = dir.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(evil.join("marker"), b"x").unwrap();
    engine
        .add("bb".into(), "../evil".to_owned(), String::new())
        .unwrap();
    engine.remove("bb", true).unwrap();
    assert!(evil.join("marker").exists());
}

fn store_load_resume_missing(dir: &PathBuf, id: &str) -> bool {
    Store::open(dir).unwrap().load_resume(id).is_err()
}

#[test]
fn dot_names_never_delete_save_dir() {
    let dir = fresh_dir();
    let settings = Settings {
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings).unwrap();
    let mut engine = Engine::new(FakeBackend::with_peers(5), store, caps(50, 200, 5));
    std::fs::create_dir_all(dir.join("downloads")).unwrap();
    engine
        .add("aa".into(), ".".to_owned(), String::new())
        .unwrap();
    engine.remove("aa", true).unwrap();
    assert!(dir.join("downloads").exists());
}

#[test]
fn resume_reuses_paused_handle_without_restore() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 1), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "b".to_owned(), String::new())
        .unwrap();
    engine.pause("aa").unwrap();
    engine.resume("aa").unwrap();
    engine.pause("bb").unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert_eq!(engine.backend().resumed, vec![0]);
    assert!(engine.backend().restored.iter().all(|(id, _)| id != "aa"));
}

#[test]
fn save_all_persists_active_jobs_for_restart() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine
        .add("aa".into(), "show".to_owned(), String::new())
        .unwrap();
    engine.tick();
    engine.save_all().unwrap();
    drop(engine);
    let mut engine2 = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    engine2.load_resumes().unwrap();
    assert_eq!(engine2.jobs().len(), 1);
    assert_eq!(engine2.jobs()[0].name, "show");
    engine2.tick();
    assert_eq!(state_of(&engine2, "aa"), JobState::Active);
}

#[test]
fn unknown_ids_rejected() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::with_peers(5));
    assert!(matches!(engine.pause("zz"), Err(EngineError::UnknownId(_))));
    assert!(matches!(
        engine.resume("zz"),
        Err(EngineError::UnknownId(_))
    ));
    assert!(matches!(
        engine.remove("zz", false),
        Err(EngineError::UnknownId(_))
    ));
}

#[test]
fn failed_backend_add_marks_error_not_active() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::with_peers(5);
    backend.fail_add = true;
    let mut engine = engine_in(&dir, caps(50, 200, 5), backend);
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Error);
    assert!(engine.jobs()[0]
        .error
        .as_deref()
        .unwrap()
        .contains("backend error"));
}

#[test]
fn failed_backend_pause_keeps_active() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::with_peers(5);
    backend.fail_pause = true;
    let mut engine = engine_in(&dir, caps(50, 200, 5), backend);
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert!(matches!(engine.pause("aa"), Err(EngineError::Backend(_))));
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
}

#[test]
fn failed_backend_remove_keeps_job_and_data() {
    let dir = fresh_dir();
    let settings = Settings {
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings).unwrap();
    let mut backend = FakeBackend::with_peers(5);
    backend.fail_remove = true;
    let mut engine = Engine::new(backend, store, caps(50, 200, 5));
    std::fs::create_dir_all(dir.join("downloads").join("show")).unwrap();
    engine
        .add("aa".into(), "show".to_owned(), String::new())
        .unwrap();
    assert!(matches!(
        engine.remove("aa", true),
        Err(EngineError::Backend(_))
    ));
    assert!(dir.join("downloads").join("show").exists());
    assert!(state_of(&engine, "aa") == JobState::Active);
}

#[test]
fn remove_drops_job_when_data_delete_fails() {
    // A data-dir cleanup failure (locked files, odd entries) must never
    // strand the job: the backend copy is already gone, so keeping our
    // record would block re-adding ("already in list") while deleting
    // again fails ("not in db").
    let dir = fresh_dir();
    let settings = Settings {
        save_path: dir.join("downloads").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings).unwrap();
    let mut engine = Engine::new(FakeBackend::with_peers(5), store, caps(50, 200, 5));
    engine
        .add("aa".into(), "show".to_owned(), String::new())
        .unwrap();
    engine.save_all().unwrap();
    // Make resume removal fail on every platform: a directory sits where the
    // resume file was.
    let resume = dir.join("resumes").join("aa.json");
    std::fs::remove_file(&resume).unwrap();
    std::fs::create_dir_all(&resume).unwrap();
    assert!(engine.remove("aa", true).is_err());
    assert!(engine.jobs().is_empty());
    std::fs::remove_dir_all(&resume).unwrap();
    engine
        .add("aa".into(), "show".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    // A plain file at the data-folder name is not ours: remove succeeds and
    // leaves it alone.
    std::fs::create_dir_all(dir.join("downloads")).unwrap();
    std::fs::write(dir.join("downloads").join("two"), b"x").unwrap();
    engine
        .add("cc".into(), "two".to_owned(), String::new())
        .unwrap();
    engine.remove("cc", true).unwrap();
    assert!(dir.join("downloads").join("two").is_file());
}

#[test]
fn set_only_files_forwards_to_live_handle() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::default());
    engine
        .add("aa".to_owned(), "job".to_owned(), String::new())
        .unwrap();
    engine.set_only_files("aa", HashSet::from([0, 2])).unwrap();
    assert_eq!(
        engine.backend().only_calls,
        vec![(0, HashSet::from([0, 2]))]
    );
    assert_eq!(engine.file_list("aa").unwrap(), None);
}

#[test]
fn set_only_files_applies_when_queued_job_admits() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 1), FakeBackend::default());
    engine
        .add("a1".to_owned(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("a2".to_owned(), "two".to_owned(), String::new())
        .unwrap();
    engine.set_only_files("a2", HashSet::from([1])).unwrap();
    assert!(engine.backend().only_calls.is_empty());
    engine.pause("a1").unwrap();
    assert_eq!(engine.backend().only_calls, vec![(1, HashSet::from([1]))]);
}

#[test]
fn set_file_priorities_forwards_to_live_handle() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::default());
    engine
        .add("aa".to_owned(), "job".to_owned(), String::new())
        .unwrap();
    engine.set_file_priorities("aa", vec![2, 0, 1]).unwrap();
    assert_eq!(engine.backend().prio_calls, vec![(0, vec![2, 0, 1])]);
}

#[test]
fn set_file_priorities_applies_when_queued_job_admits() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 1), FakeBackend::default());
    engine
        .add("a1".to_owned(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("a2".to_owned(), "two".to_owned(), String::new())
        .unwrap();
    engine.set_file_priorities("a2", vec![1, 0]).unwrap();
    assert!(engine.backend().prio_calls.is_empty());
    engine.pause("a1").unwrap();
    assert_eq!(engine.backend().prio_calls, vec![(1, vec![1, 0])]);
}

#[test]
fn file_selection_unknown_id_errors() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::default());
    assert!(matches!(
        engine.file_list("nope"),
        Err(EngineError::UnknownId(_))
    ));
    assert!(matches!(
        engine.set_only_files("nope", HashSet::new()),
        Err(EngineError::UnknownId(_))
    ));
}

/// Nothing would download any more, and the window could not undo it.
#[test]
fn a_torrent_cannot_be_left_without_files() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::default());
    engine
        .add("aa".to_owned(), "job".to_owned(), String::new())
        .unwrap();
    assert!(engine.set_only_files("aa", HashSet::new()).is_err());
    assert!(engine.backend().only_calls.is_empty());
}

#[test]
fn selected_files_reflects_backend_state() {
    let dir = fresh_dir();
    let backend = FakeBackend {
        only: Some(vec![1]),
        ..Default::default()
    };
    let mut engine = engine_in(&dir, caps(50, 200, 5), backend);
    engine
        .add("aa".to_owned(), "job".to_owned(), String::new())
        .unwrap();
    assert_eq!(engine.selected_files("aa").unwrap(), Some(vec![1]));
    assert!(matches!(
        engine.selected_files("nope"),
        Err(EngineError::UnknownId(_))
    ));
}

#[test]
fn add_options_are_passed_in_add_spec_on_admission() {
    let dir = fresh_dir();
    let save = dir.join("save");
    std::fs::create_dir_all(save.join("MyShow")).unwrap();
    std::fs::write(save.join("MyShow").join("a.bin"), b"data").unwrap();
    std::fs::create_dir_all(save.join("Other")).unwrap();
    std::fs::write(save.join("Other").join("keep.bin"), b"data").unwrap();
    let backend = FakeBackend {
        files: listed("a.bin"),
        ..Default::default()
    };
    let mut engine = engine_in(&dir, caps(50, 200, 5), backend);
    engine
        .add_with_options(
            "aa".to_owned(),
            "MyShow".to_owned(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                paused: true,
                only_files: Some(HashSet::from([2, 0])),
                priorities: Some(vec![2, 0, 1]),
                layout: ContentLayout::Subfolder,
                ..Default::default()
            },
        )
        .unwrap();
    // Paused adds do not touch the backend until resumed.
    assert_eq!(state_of(&engine, "aa"), JobState::Paused);
    assert!(engine.backend().specs.is_empty());
    engine.resume("aa").unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert_eq!(
        engine.backend().specs,
        vec![(
            "aa".to_owned(),
            AddSpec {
                output_dir: save.to_string_lossy().into_owned(),
                folder: "MyShow".to_owned(),
                only_files: Some(vec![0, 2]),
                file_priorities: Some(vec![2, 0, 1]),
                sequential: None,
            }
        )]
    );
    assert_eq!(
        engine.backend().only_calls,
        vec![(0, HashSet::from([0, 2]))]
    );
    assert_eq!(engine.backend().prio_calls, vec![(0, vec![2, 0, 1])]);
    // Removing with data deletes only this torrent's folder, not siblings.
    engine.remove("aa", true).unwrap();
    assert!(!save.join("MyShow").exists());
    assert!(save.join("Other").join("keep.bin").is_file());
}

#[test]
fn not_ready_job_stays_queued_and_other_jobs_start() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::default();
    backend.not_ready.insert("aa".to_owned());
    let mut engine = engine_in(&dir, caps(50, 200, 1), backend);
    engine
        .add("aa".to_owned(), "one".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Queued);
    engine
        .add("bb".to_owned(), "two".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Queued);
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
    // Once metadata is ready the queued job admits on the next tick.
    engine.backend_mut().not_ready.remove("aa");
    engine.pause("bb").unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
}

#[test]
fn queued_sources_skip_active_jobs() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::default();
    let source =
        pixeltorrent::peersession::encode_source(&pixeltorrent::peersession::Source::Magnet {
            link: "magnet:?xt=urn:btih:aa".to_owned(),
        });
    backend.sources.insert("aa".to_owned(), source.clone());
    let mut engine = engine_in(&dir, caps(50, 200, 1), backend);
    engine
        .add("11".to_owned(), "live".to_owned(), String::new())
        .unwrap();
    engine
        .add("aa".to_owned(), "one".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Queued);
    assert_eq!(engine.queued_sources(), vec![("aa".to_owned(), source)]);
    engine.pause("11").unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert!(engine.queued_sources().is_empty());
}

#[test]
fn save_all_saves_queue_even_when_one_resume_fails() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(50, 200, 5), FakeBackend::default());
    engine
        .add("aa".to_owned(), "one".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".to_owned(), "two".to_owned(), String::new())
        .unwrap();
    // A directory where the first resume file goes makes that write fail.
    std::fs::create_dir_all(dir.join("resumes").join("aa.json")).unwrap();
    assert!(engine.save_all().is_err());
    assert!(dir.join("resumes").join("bb.json").is_file());
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        store.load_queue().unwrap(),
        vec!["aa".to_owned(), "bb".to_owned()]
    );
}

#[test]
fn bytes_checked_are_not_bytes_downloaded() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::with_peers(5);
    // librqbit reports its check as progress.
    backend.stats.downloaded_bytes = backend.stats.size_bytes;
    let checking = backend.checking.clone();
    checking.store(true, Ordering::SeqCst);
    let mut engine = engine_in(&dir, caps(50, 200, 5), backend);
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine.tick();
    checking.store(false, Ordering::SeqCst);
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
}

/// `downloads/MyShow/f.bin` with an empty `sub` beside it, for a fake backend
/// that lists `file` as the torrent's.
fn one_file(file: impl Fn(&std::path::Path) -> String) -> (Engine<FakeBackend>, PathBuf) {
    let dir = fresh_dir();
    let save = dir.join("downloads");
    let settings = Settings {
        save_path: save.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings).unwrap();
    let show = save.join("MyShow");
    std::fs::create_dir_all(show.join("sub")).unwrap();
    std::fs::write(show.join("f.bin"), b"x").unwrap();
    let backend = FakeBackend {
        files: listed(&file(&show)),
        ..FakeBackend::with_peers(5)
    };
    (Engine::new(backend, store, caps(50, 200, 5)), show)
}

#[test]
fn an_unsafe_listed_path_is_refused_even_when_it_resolves_inside() {
    let climbing = |_: &std::path::Path| "sub/../f.bin".to_owned();
    let absolute = |show: &std::path::Path| show.join("f.bin").to_string_lossy().into_owned();
    for file in [&climbing as &dyn Fn(&std::path::Path) -> String, &absolute] {
        let (mut engine, show) = one_file(file);
        engine
            .add("aa".into(), "MyShow".to_owned(), String::new())
            .unwrap();

        let err = engine.remove("aa", true).unwrap_err().to_string();

        assert!(err.contains("unsafe path"), "{err}");
        assert!(show.join("f.bin").exists());
    }
}

#[test]
fn an_unsafe_folder_name_is_refused_even_when_it_resolves_inside() {
    let (mut engine, show) = one_file(|_| "f.bin".to_owned());
    let save = show.parent().unwrap().to_string_lossy().into_owned();
    let folder = Some("MyShow/../MyShow".to_owned());
    engine
        .add_import("aa".into(), "MyShow".to_owned(), save, folder, true, false)
        .unwrap();

    let err = engine.remove("aa", true).unwrap_err().to_string();

    assert!(err.contains("unsafe folder"), "{err}");
    assert!(show.join("f.bin").exists());
    assert_eq!(engine.jobs().len(), 1);
}
