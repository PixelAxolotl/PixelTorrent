//! Torrent priorities, the smart queue, the activity record and trackers from
//! a second copy.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::activity::Kind;
use pixeltorrent::engine::{
    Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, Priority, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
struct Fake {
    /// Bytes received, per job.
    fetched: HashMap<String, u64>,
    extra: HashMap<String, Vec<String>>,
    opened: Vec<String>,
    /// File selection, per job; gone when the torrent is closed.
    only: HashMap<String, Vec<usize>>,
}

impl Backend for Fake {
    type Handle = String;

    fn add_torrent(&mut self, id: &str) -> Result<String, EngineError> {
        self.opened.push(id.into());
        Ok(id.into())
    }
    fn restore_torrent(&mut self, id: &str, _: &[u8]) -> Result<String, EngineError> {
        self.add_torrent(id)
    }
    fn pause_torrent(&mut self, _: &String) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _: &String) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, id: &String) -> Result<(), EngineError> {
        self.only.remove(id);
        Ok(())
    }
    fn set_peer_limit(&mut self, _: &String, _: u32) {}
    fn set_output_dir(&mut self, _: &str, _: String) {}
    fn source_data(&self, _: &str) -> Option<Vec<u8>> {
        Some(b"{}".to_vec())
    }
    fn is_checking(&self, _: &String) -> bool {
        false
    }
    fn file_list(&self, _: &String) -> Option<Vec<ListedFile>> {
        None
    }
    fn current_only(&self, id: &String) -> Option<Vec<usize>> {
        self.only.get(id).cloned()
    }
    fn set_only_files(&mut self, id: &String, only: &HashSet<usize>) {
        let mut only: Vec<usize> = only.iter().copied().collect();
        only.sort_unstable();
        self.only.insert(id.clone(), only);
    }
    fn current_priorities(&self, _: &String) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _: &String, _: &[usize]) {}
    fn resolve_files(&self, _: &str) -> Result<Vec<ListedFile>, EngineError> {
        Ok(Vec::new())
    }
    fn peer_rows(&self, _: &String) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _: &String) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _: &String) -> u64 {
        0
    }
    fn stats(&self, id: &String) -> TorrentStats {
        TorrentStats {
            size_bytes: 1000,
            fetched_bytes: self.fetched.get(id).copied().unwrap_or(0),
            ..Default::default()
        }
    }
    fn resume_data(&self, _: &String) -> Vec<u8> {
        b"{}".to_vec()
    }
    fn set_extra_trackers(&mut self, id: &str, trackers: &[String]) {
        self.extra.insert(id.into(), trackers.to_vec());
    }
    fn known_trackers(&self, _: &str) -> Vec<String> {
        vec!["udp://known:80".into()]
    }
}

fn dir() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-queue-{}-{id}", std::process::id()));
    temp::prepare(&dir);
    dir
}

fn open(dir: &PathBuf, max_active: u32) -> Engine<Fake> {
    let caps = EngineCaps {
        per_torrent: 100,
        total: 200,
        max_active,
    };
    let mut engine = Engine::new(Fake::default(), Store::open(dir).unwrap(), caps);
    engine.set_stall_after(60);
    engine
}

fn add(engine: &mut Engine<Fake>, ids: &[&str]) {
    for id in ids {
        engine
            .add((*id).into(), (*id).into(), String::new())
            .unwrap();
    }
}

fn state(engine: &Engine<Fake>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .state
}

fn listed(engine: &Engine<Fake>) -> Vec<String> {
    engine.jobs().into_iter().map(|j| j.id).collect()
}

/// Ten seconds at a time; `busy` receive data each time.
fn wait(engine: &mut Engine<Fake>, secs: u64, busy: &[&str]) {
    for _ in 0..secs / 10 {
        for id in busy {
            *engine
                .backend_mut()
                .fetched
                .entry((*id).into())
                .or_default() += 1;
        }
        engine.tick_elapsed(10);
    }
}

#[test]
fn a_free_slot_goes_to_the_highest_priority_and_manual_order_holds_within_it() {
    let mut e = open(&dir(), 1);
    add(&mut e, &["a", "b", "c", "d"]);
    e.set_priority("c", Priority::High).unwrap();
    e.set_priority("d", Priority::High).unwrap();
    assert_eq!(state(&e, "a"), JobState::Active, "nothing is interrupted");
    assert_eq!(listed(&e), ["c", "d", "a", "b"]);
    // Moving steps over torrents of the same priority only.
    e.move_up("d").unwrap();
    assert_eq!(listed(&e), ["d", "c", "a", "b"]);
    e.move_up("d").unwrap();
    assert_eq!(listed(&e), ["d", "c", "a", "b"]);
    e.move_down("a").unwrap();
    assert_eq!(listed(&e), ["d", "c", "b", "a"]);
    e.pause("a").unwrap();
    assert_eq!(state(&e, "d"), JobState::Active);
    assert_eq!(state(&e, "c"), JobState::Queued);
}

#[test]
fn priority_and_order_come_back_after_a_restart() {
    let dir = dir();
    let mut e = open(&dir, 1);
    add(&mut e, &["a", "b"]);
    e.set_priority("b", Priority::Urgent).unwrap();
    e.save_all().unwrap();

    let mut again = open(&dir, 1);
    again.load_resumes().unwrap();
    assert_eq!(listed(&again), ["b", "a"]);
    assert_eq!(state(&again, "b"), JobState::Active);
    assert_eq!(state(&again, "a"), JobState::Queued);
    again.set_priority("b", Priority::Normal).unwrap();
    assert_eq!(listed(&again), ["a", "b"], "the order set by hand is kept");
}

#[test]
fn a_stalled_download_lends_its_slot_only_when_the_smart_queue_is_on() {
    let mut e = open(&dir(), 1);
    add(&mut e, &["a", "b"]);
    wait(&mut e, 120, &[]);
    assert_eq!(state(&e, "b"), JobState::Queued);

    e.set_smart_queue(true);
    assert_eq!(state(&e, "a"), JobState::Active, "it keeps trying");
    assert_eq!(state(&e, "b"), JobState::Active);

    // It recovers: the one served last waits again.
    wait(&mut e, 10, &["a"]);
    assert_eq!(state(&e, "a"), JobState::Active);
    assert_eq!(state(&e, "b"), JobState::Queued);
}

#[test]
fn stalled_downloads_do_not_pile_up_and_turning_it_off_restores_the_limit() {
    let mut e = open(&dir(), 1);
    add(&mut e, &["a", "b", "c", "d"]);
    e.set_smart_queue(true);
    wait(&mut e, 300, &[]);
    let running = e
        .jobs()
        .iter()
        .filter(|j| j.state == JobState::Active)
        .count();
    assert_eq!(running, 2, "one slot and one borrowed");
    e.set_smart_queue(false);
    assert_eq!(state(&e, "a"), JobState::Active);
    assert_eq!(state(&e, "b"), JobState::Queued);
}

#[test]
fn pauses_and_forced_starts_are_left_alone_by_the_smart_queue() {
    let mut e = open(&dir(), 1);
    add(&mut e, &["a", "b", "c"]);
    e.pause("b").unwrap();
    e.force_start("c").unwrap();
    e.set_smart_queue(true);
    wait(&mut e, 120, &[]);
    assert_eq!(state(&e, "b"), JobState::Paused);
    assert_eq!(state(&e, "c"), JobState::Active);
    wait(&mut e, 10, &["a", "c"]);
    assert_eq!(state(&e, "a"), JobState::Active);
    assert_eq!(state(&e, "c"), JobState::Active);
}

fn kinds(engine: &Engine<Fake>, id: &str) -> Vec<Kind> {
    let details = engine.details(id).unwrap();
    details.activity.iter().map(|e| e.kind).collect()
}

#[test]
fn activity_is_recorded_once_per_change_and_kept_over_a_restart() {
    let dir = dir();
    let mut e = open(&dir, 5);
    add(&mut e, &["a"]);
    wait(&mut e, 30, &["a"]);
    e.pause("a").unwrap();
    wait(&mut e, 10, &[]);
    e.resume("a").unwrap();
    wait(&mut e, 30, &["a"]);
    let seen = kinds(&e, "a");
    assert_eq!(seen.first(), Some(&Kind::Added));
    assert_eq!(seen.iter().filter(|k| **k == Kind::Paused).count(), 1);
    assert_eq!(seen.iter().filter(|k| **k == Kind::Resumed).count(), 1);
    assert_eq!(seen.last(), Some(&Kind::Downloading));
    e.save_all().unwrap();

    let mut again = open(&dir, 5);
    again.load_resumes().unwrap();
    wait(&mut again, 30, &["a"]);
    let after = kinds(&again, "a");
    assert_eq!(after[..seen.len()], seen[..]);
    assert_eq!(after.iter().filter(|k| **k == Kind::Added).count(), 1);
}

#[test]
fn new_trackers_are_added_once_and_the_torrent_is_opened_again() {
    let dir = dir();
    let mut e = open(&dir, 5);
    add(&mut e, &["a"]);
    wait(&mut e, 10, &["a"]);
    let offered: Vec<String> = ["udp://known:80", "udp://new:80", "udp://new:80", "junk"]
        .map(String::from)
        .into();
    assert_eq!(e.new_trackers("a", &offered), ["udp://new:80"]);
    assert_eq!(e.add_trackers("a", &offered).unwrap(), 1);
    assert_eq!(e.backend_mut().extra["a"], ["udp://new:80"]);
    assert_eq!(e.backend_mut().opened, ["a", "a"]);
    assert_eq!(state(&e, "a"), JobState::Active);
    assert_eq!(e.torrent_count(), 1);
    assert_eq!(e.add_trackers("a", &offered).unwrap(), 0);
    e.save_all().unwrap();

    let mut again = open(&dir, 5);
    again.load_resumes().unwrap();
    assert_eq!(again.backend_mut().extra["a"], ["udp://new:80"]);
}

#[test]
fn opening_again_for_trackers_keeps_the_file_selection_and_stays_closed_when_paused() {
    let dir = dir();
    let mut e = open(&dir, 5);
    add(&mut e, &["a"]);
    wait(&mut e, 10, &["a"]);
    e.backend_mut().only.insert("a".into(), vec![1]);
    e.add_trackers("a", &["udp://new:80".into()]).unwrap();
    assert_eq!(e.backend_mut().only["a"], [1]);

    // Paused: the selection is saved, though the torrent stays closed.
    e.pause("a").unwrap();
    e.add_trackers("a", &["udp://other:80".into()]).unwrap();
    assert_eq!(state(&e, "a"), JobState::Paused);
    e.resume("a").unwrap();
    assert_eq!(e.backend_mut().only["a"], [1]);
}
