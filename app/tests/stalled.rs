//! Downloads that stop getting data, and the space unfinished ones still need.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::disk_forecast::Remaining;
use pixeltorrent::engine::{
    AddOptions, Backend, Engine, EngineCaps, EngineError, Job, JobState, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
struct Fake {
    stats: TorrentStats,
    checking: bool,
    files: Vec<ListedFile>,
    only: Option<Vec<usize>>,
    progress: Vec<u64>,
}

impl Backend for Fake {
    type Handle = ();

    fn add_torrent(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn restore_torrent(&mut self, _: &str, _: &[u8]) -> Result<(), EngineError> {
        Ok(())
    }
    fn pause_torrent(&mut self, _: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _: &(), _: u32) {}
    fn set_output_dir(&mut self, _: &str, _: String) {}
    fn source_data(&self, _: &str) -> Option<Vec<u8>> {
        None
    }
    fn is_checking(&self, _: &()) -> bool {
        self.checking
    }
    fn file_list(&self, _: &()) -> Option<Vec<ListedFile>> {
        (!self.files.is_empty()).then(|| self.files.clone())
    }
    fn current_only(&self, _: &()) -> Option<Vec<usize>> {
        self.only.clone()
    }
    fn set_only_files(&mut self, _: &(), _: &HashSet<usize>) {}
    fn current_priorities(&self, _: &()) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _: &(), _: &[usize]) {}
    fn resolve_files(&self, _: &str) -> Result<Vec<ListedFile>, EngineError> {
        Ok(Vec::new())
    }
    fn peer_rows(&self, _: &()) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _: &()) -> Vec<u64> {
        self.progress.clone()
    }
    fn session_uploaded(&self, _: &()) -> u64 {
        0
    }
    fn stats(&self, _: &()) -> TorrentStats {
        self.stats.clone()
    }
    fn resume_data(&self, _: &()) -> Vec<u8> {
        b"{}".to_vec()
    }
}

/// One download of 1000 bytes that counts as stalled after a minute.
fn engine(max_active: u32) -> Engine<Fake> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-stalled-{}-{id}", std::process::id()));
    temp::prepare(&dir);
    let fake = Fake {
        stats: TorrentStats {
            size_bytes: 1000,
            ..Default::default()
        },
        ..Default::default()
    };
    let caps = EngineCaps {
        per_torrent: 100,
        total: 200,
        max_active,
    };
    let mut engine = Engine::new(fake, Store::open(&dir).unwrap(), caps);
    engine.set_stall_after(60);
    engine
        .add("aa".into(), "Show".into(), String::new())
        .unwrap();
    engine
}

fn wait(engine: &mut Engine<Fake>, secs: u64) {
    for _ in 0..secs / 10 {
        engine.tick_elapsed(10);
    }
}

fn first(engine: &Engine<Fake>) -> Job {
    engine.jobs().remove(0)
}

#[test]
fn a_download_without_data_is_flagged_after_the_interval_until_data_comes() {
    let mut e = engine(5);
    wait(&mut e, 50);
    assert_eq!(first(&e).stalled, None);
    wait(&mut e, 20);
    let stalled = first(&e).stalled.expect("stalled");
    assert!(stalled.secs >= 60);
    assert_eq!(first(&e).state, JobState::Active, "it keeps trying");

    // Data that no finished piece holds yet is progress too.
    e.backend_mut().stats.fetched_bytes = 5;
    wait(&mut e, 10);
    assert_eq!(first(&e).stalled, None);
    wait(&mut e, 50);
    assert_eq!(first(&e).stalled, None, "the count starts over");
    wait(&mut e, 10);
    assert!(first(&e).stalled.is_some());
}

#[test]
fn the_reason_says_what_is_known_about_the_peers() {
    let mut e = engine(5);
    wait(&mut e, 70);
    let mut reason = |peers, seeds, peers_seen| {
        let stats = &mut e.backend_mut().stats;
        (stats.peers, stats.seeds, stats.peers_seen) = (peers, seeds, peers_seen);
        wait(&mut e, 10);
        first(&e).stalled.unwrap().reason
    };
    assert_eq!(reason(0, 0, 0), "no peers found");
    assert_eq!(reason(0, 0, 7), "none of the 7 peers found can be reached");
    assert_eq!(reason(3, 0, 7), "3 peers connected, none has everything");
    assert_eq!(reason(1, 1, 7), "1 peer connected, not sending");
}

#[test]
fn only_a_running_unfinished_download_can_stall() {
    // Paused, and the wait starts over on resume.
    let mut e = engine(5);
    wait(&mut e, 70);
    e.pause("aa").unwrap();
    assert_eq!(first(&e).stalled, None);
    e.resume("aa").unwrap();
    assert_eq!(first(&e).stalled, None);

    // Checking files.
    let mut e = engine(5);
    e.backend_mut().checking = true;
    wait(&mut e, 120);
    assert_eq!(first(&e).stalled, None);

    // Seeding.
    let mut e = engine(5);
    e.backend_mut().stats.downloaded_bytes = 1000;
    wait(&mut e, 120);
    assert_eq!(first(&e).stalled, None);

    // Turned off.
    let mut e = engine(5);
    e.set_stall_after(0);
    wait(&mut e, 120);
    assert_eq!(first(&e).stalled, None);
}

#[test]
fn space_is_needed_for_the_selected_files_of_unfinished_downloads() {
    let mut e = engine(1);
    let file = |index, len| ListedFile {
        index,
        path: format!("{index}.mkv"),
        len,
    };
    let backend = e.backend_mut();
    backend.files = vec![file(0, 600), file(1, 400), file(2, 50)];
    backend.only = Some(vec![0, 1]);
    backend.progress = vec![100, 0, 0];
    // Queued without its file list, and one the user paused.
    e.add("bb".into(), "Magnet".into(), String::new()).unwrap();
    let paused = AddOptions {
        paused: true,
        ..Default::default()
    };
    e.add_with_options("cc".into(), "Paused".into(), String::new(), paused)
        .unwrap();
    e.tick_elapsed(1);

    let needs = e.space_needs();
    let names: Vec<&str> = needs.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["Show", "Magnet"]);
    let Remaining::Files(files) = &needs[0].remaining else {
        panic!("the files are known");
    };
    let files: Vec<(u64, u64)> = files.iter().map(|f| (f.len, f.have)).collect();
    assert_eq!(files, [(600, 100), (400, 0)]);
    assert!(matches!(needs[1].remaining, Remaining::Unknown));

    e.backend_mut().stats.downloaded_bytes = 1000;
    e.tick_elapsed(1);
    let needs = e.space_needs();
    assert!(needs.iter().all(|n| n.name != "Show"), "it is finished");
}
