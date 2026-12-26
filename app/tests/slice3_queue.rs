#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, JobState, TorrentStats};
use pixeltorrent::store::Store;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(500);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-s3q-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct QueueFake;

impl Backend for QueueFake {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        Ok(0)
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
    fn file_list(&self, _handle: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
        None
    }
    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _handle: &usize, _only: &std::collections::HashSet<usize>) {}
    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}
    fn resolve_files(
        &self,
        _link: &str,
    ) -> Result<Vec<pixeltorrent::peersession::ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }
    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn peer_rows(&self, _handle: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }
}

fn engine_in(dir: &PathBuf, max_active: u32) -> Engine<QueueFake> {
    Engine::new(
        QueueFake,
        Store::open(dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active,
        },
    )
}

fn ids(engine: &Engine<QueueFake>) -> Vec<String> {
    engine.jobs().iter().map(|j| j.id.clone()).collect()
}

fn add3(engine: &mut Engine<QueueFake>) {
    for (id, name) in [("aa", "a"), ("bb", "b"), ("cc", "c")] {
        engine
            .add(id.into(), name.to_owned(), String::new())
            .unwrap();
    }
}

#[test]
fn move_up_down_reorders_admission() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, 1);
    add3(&mut engine);
    // aa active, bb/cc queued. Park everything, then move cc to top.
    engine.pause("aa").unwrap();
    engine.pause("bb").unwrap();
    engine.move_up("cc").unwrap();
    engine.move_up("cc").unwrap();
    assert_eq!(ids(&engine), vec!["cc", "aa", "bb"]);
    engine.tick();
    let jobs = engine.jobs();
    assert_eq!(jobs[0].id, "cc");
    assert_eq!(jobs[0].state, JobState::Active);
}

#[test]
fn move_at_ends_is_noop_and_unknown_errors() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, 5);
    add3(&mut engine);
    engine.move_up("aa").unwrap();
    engine.move_down("cc").unwrap();
    assert_eq!(ids(&engine), vec!["aa", "bb", "cc"]);
    assert!(matches!(
        engine.move_up("nope"),
        Err(EngineError::UnknownId(_))
    ));
    assert!(matches!(
        engine.move_down("nope"),
        Err(EngineError::UnknownId(_))
    ));
}

#[test]
fn resume_keeps_position() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, 5);
    add3(&mut engine);
    engine.pause("bb").unwrap();
    engine.resume("bb").unwrap();
    assert_eq!(ids(&engine), vec!["aa", "bb", "cc"]);
}

#[test]
fn order_survives_restart_with_unknown_appended() {
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, 5);
    add3(&mut engine);
    engine.move_up("cc").unwrap();
    engine.save_all().unwrap();
    // Simulate an id the saved order doesn't know: drop bb from the queue.
    let store = Store::open(&dir).unwrap();
    let mut queue = store.load_queue().unwrap();
    queue.retain(|id| id != "bb");
    store.save_queue(&queue).unwrap();

    let mut fresh = engine_in(&dir, 5);
    fresh.load_resumes().unwrap();
    // Saved order first (aa, cc), unknown bb appends at the end.
    assert_eq!(ids(&fresh), vec!["aa", "cc", "bb"]);
}

#[test]
fn moving_to_an_end_keeps_the_order_and_the_other_priorities() {
    use pixeltorrent::engine::Priority;
    let dir = fresh_dir();
    let mut engine = engine_in(&dir, 5);
    for id in ["aa", "bb", "cc", "dd", "ee"] {
        engine.add(id.into(), id.to_owned(), String::new()).unwrap();
    }
    let chosen = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    // The order they were clicked in does not matter.
    engine.move_to_end(&chosen(&["dd", "bb"]), true).unwrap();
    assert_eq!(ids(&engine), ["bb", "dd", "aa", "cc", "ee"]);
    engine.move_to_end(&chosen(&["bb", "aa"]), false).unwrap();
    assert_eq!(ids(&engine), ["dd", "cc", "ee", "bb", "aa"]);

    engine.set_priority("ee", Priority::High).unwrap();
    engine.move_to_end(&chosen(&["aa"]), true).unwrap();
    assert_eq!(ids(&engine), ["ee", "aa", "dd", "cc", "bb"]);

    let before = ids(&engine);
    assert!(matches!(
        engine.move_to_end(&chosen(&["aa", "nope"]), false),
        Err(EngineError::UnknownId(_))
    ));
    assert_eq!(ids(&engine), before);

    // "ee" is Normal again: its own place in the queue was left alone.
    engine.set_priority("ee", Priority::Normal).unwrap();
    assert_eq!(ids(&engine), ["aa", "dd", "ee", "cc", "bb"]);
    engine.save_all().unwrap();
    let saved = Store::open(&dir).unwrap().load_queue().unwrap();
    assert_eq!(saved, ids(&engine));
}
