#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::{Settings, Store};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-engine-pause-caps-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeBackend {
    next: usize,
    limits: HashMap<usize, u32>,
    sources: HashMap<String, Vec<u8>>,
}

impl Backend for FakeBackend {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let handle = self.next;
        self.next += 1;
        Ok(handle)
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

    fn set_peer_limit(&mut self, handle: &usize, limit: u32) {
        self.limits.insert(*handle, limit);
    }

    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}

    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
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

    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }

    fn configure_add(&mut self, _infohash: &str, _spec: &AddSpec) {}
}

fn caps(per_torrent: u32, total: u32, max_active: u32) -> EngineCaps {
    EngineCaps {
        per_torrent,
        total,
        max_active,
    }
}

fn engine_in(dir: &Path, caps: EngineCaps, backend: FakeBackend) -> Engine<FakeBackend> {
    Engine::new(backend, Store::open(dir).unwrap(), caps)
}

fn state_of(engine: &Engine<FakeBackend>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .state
}

fn paused_flag(dir: &Path, id: &str) -> bool {
    let raw = std::fs::read(dir.join("resumes").join(format!("{id}.json"))).unwrap();
    let file: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    file["paused"].as_bool().unwrap()
}

#[test]
fn pause_and_resume_queued_job_without_handle_persist_resume_file() {
    let dir = fresh_dir();
    let mut backend = FakeBackend::default();
    backend
        .sources
        .insert("bb".to_owned(), br#"{"t":1}"#.to_vec());
    let mut engine = engine_in(&dir, caps(50, 200, 1), backend);
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "b".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert!(engine.queued_sources().iter().any(|(id, _)| id == "bb"));

    engine.pause("bb").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Paused);
    assert!(paused_flag(&dir, "bb"));

    // The slot is still taken by "aa", so "bb" stays queued with no handle;
    // the resume file must still record the unpaused flip.
    engine.resume("bb").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert!(engine.queued_sources().iter().any(|(id, _)| id == "bb"));
    assert!(!paused_flag(&dir, "bb"));
}

#[test]
fn zero_caps_from_bad_settings_still_admit_a_job() {
    let dir = fresh_dir();
    let settings = Settings {
        per_torrent_cap: 0,
        total_cap: 0,
        max_active: 0,
        ..Default::default()
    };
    let caps = EngineCaps::from(&settings);
    assert_eq!(caps.per_torrent, 1);
    assert_eq!(caps.total, 1);
    assert_eq!(caps.max_active, 1);

    let mut engine = engine_in(&dir, caps, FakeBackend::default());
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    engine.tick();
    assert_eq!(
        engine
            .backend()
            .limits
            .values()
            .copied()
            .collect::<Vec<_>>(),
        vec![1]
    );
}

#[test]
fn zero_caps_passed_directly_still_admit_a_job() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, caps(0, 0, 0), FakeBackend::default());
    engine
        .add("aa".into(), "a".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);

    engine
        .add("bb".into(), "b".to_owned(), String::new())
        .unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    engine.set_caps(caps(0, 0, 0));
    engine.pause("aa").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
}
