//! Per-torrent limits, force start and the low-disk hold, against a fake
//! backend that records what the engine asks of it.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{
    Backend, Engine, EngineCaps, EngineError, JobState, TorrentLimits, TorrentStats,
};
use pixeltorrent::store::Store;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-tc-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct Log {
    next: usize,
    applied: Vec<(usize, u32, u32)>,
    paused: Vec<usize>,
    resumed: Vec<usize>,
    removed: Vec<usize>,
    added: Vec<String>,
    uploaded: u64,
    size: u64,
    downloaded: u64,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Log>>);

impl Fake {
    fn new() -> Self {
        Fake(Arc::new(Mutex::new(Log {
            size: 1000,
            ..Default::default()
        })))
    }
}

impl Backend for Fake {
    type Handle = usize;

    fn set_torrent_limits(&mut self, handle: &usize, down_kbps: u32, up_kbps: u32) -> bool {
        self.0
            .lock()
            .unwrap()
            .applied
            .push((*handle, down_kbps, up_kbps));
        true
    }
    fn add_torrent(&mut self, infohash: &str) -> Result<usize, EngineError> {
        let mut log = self.0.lock().unwrap();
        log.next += 1;
        let handle = log.next;
        log.added.push(infohash.to_owned());
        Ok(handle)
    }
    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }
    fn pause_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.0.lock().unwrap().paused.push(*handle);
        Ok(())
    }
    fn resume_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.0.lock().unwrap().resumed.push(*handle);
        Ok(())
    }
    fn remove_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.0.lock().unwrap().removed.push(*handle);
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
        let log = self.0.lock().unwrap();
        TorrentStats {
            size_bytes: log.size,
            downloaded_bytes: log.downloaded,
            ..Default::default()
        }
    }
    fn session_uploaded(&self, _handle: &usize) -> u64 {
        self.0.lock().unwrap().uploaded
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

fn engine_in(dir: &PathBuf, max_active: u32) -> (Engine<Fake>, Fake) {
    let fake = Fake::new();
    let engine = Engine::new(
        fake.clone(),
        Store::open(dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active,
        },
    );
    (engine, fake)
}

fn add(engine: &mut Engine<Fake>, id: &str) {
    engine
        .add(id.to_owned(), id.to_owned(), String::new())
        .unwrap();
}

fn state(engine: &Engine<Fake>, id: &str) -> JobState {
    engine.jobs().iter().find(|j| j.id == id).unwrap().state
}

#[test]
fn force_start_ignores_the_queue_limit_and_keeps_its_slot_free() {
    let dir = fresh_dir();
    let (mut engine, _fake) = engine_in(&dir, 1);
    for id in ["aa", "bb", "cc"] {
        add(&mut engine, id);
    }
    assert_eq!(state(&engine, "aa"), JobState::Active);
    assert_eq!(state(&engine, "bb"), JobState::Queued);

    engine.force_start("bb").unwrap();
    assert_eq!(state(&engine, "bb"), JobState::Active);
    assert!(engine.is_forced("bb"));
    // The forced job did not take the single normal slot.
    assert_eq!(state(&engine, "aa"), JobState::Active);
    assert_eq!(state(&engine, "cc"), JobState::Queued);

    // Pausing the normal job frees its slot for the next in line.
    engine.pause("aa").unwrap();
    assert_eq!(state(&engine, "cc"), JobState::Active);
}

#[test]
fn force_start_works_on_a_paused_job_and_pause_returns_it_to_the_queue() {
    let dir = fresh_dir();
    let (mut engine, _fake) = engine_in(&dir, 1);
    add(&mut engine, "aa");
    add(&mut engine, "bb");
    engine.pause("bb").unwrap();
    engine.force_start("bb").unwrap();
    assert_eq!(state(&engine, "bb"), JobState::Active);
    engine.pause("bb").unwrap();
    assert!(!engine.is_forced("bb"));
    assert_eq!(state(&engine, "bb"), JobState::Paused);
    assert!(engine.force_start("nope").is_err());
}

#[test]
fn force_start_survives_a_restart_even_with_no_free_slots() {
    let dir = fresh_dir();
    {
        let (mut engine, _fake) = engine_in(&dir, 1);
        add(&mut engine, "aa");
        add(&mut engine, "bb");
        engine.force_start("bb").unwrap();
        engine.save_all().unwrap();
    }
    // The engine clamps the active limit to at least one, so the free slot
    // goes to "aa" (first in queue) and the forced job runs beside it.
    let (mut engine, _fake) = engine_in(&dir, 1);
    engine.load_resumes().unwrap();
    assert!(engine.is_forced("bb"));
    assert_eq!(state(&engine, "bb"), JobState::Active);
    assert_eq!(state(&engine, "aa"), JobState::Active);
}

#[test]
fn disk_block_holds_running_and_new_downloads_until_released() {
    let dir = fresh_dir();
    let (mut engine, fake) = engine_in(&dir, 5);
    add(&mut engine, "aa");
    assert_eq!(state(&engine, "aa"), JobState::Active);

    engine.set_disk_block(Some("low on space".to_owned()));
    assert_eq!(engine.disk_block(), Some("low on space"));
    assert_eq!(state(&engine, "aa"), JobState::Queued);
    assert_eq!(fake.0.lock().unwrap().paused.len(), 1);

    add(&mut engine, "bb");
    assert_eq!(state(&engine, "bb"), JobState::Queued);

    // A forced job is the user's explicit choice and still starts.
    add(&mut engine, "cc");
    engine.force_start("cc").unwrap();
    assert_eq!(state(&engine, "cc"), JobState::Active);

    engine.set_disk_block(None);
    assert_eq!(engine.disk_block(), None);
    assert_eq!(state(&engine, "aa"), JobState::Active);
    assert_eq!(state(&engine, "bb"), JobState::Active);
    assert!(!fake.0.lock().unwrap().resumed.is_empty());
}

#[test]
fn own_speed_limits_override_the_group_caps_live() {
    let dir = fresh_dir();
    let (mut engine, fake) = engine_in(&dir, 5);
    add(&mut engine, "aa");
    engine
        .set_torrent_limits(
            "aa",
            TorrentLimits {
                down_kbps: 100,
                up_kbps: 0,
                ratio: 0.0,
                ..Default::default()
            },
        )
        .unwrap();
    // The group says 500 down / 40 up; the torrent's own download cap wins,
    // its unset upload cap falls back to the group's.
    let mut group = BTreeMap::new();
    group.insert("aa".to_owned(), (500u32, 40u32));
    engine.apply_torrent_limits(&group);
    assert_eq!(fake.0.lock().unwrap().applied, vec![(1, 100, 40)]);
    // Unchanged limits are not pushed again.
    engine.apply_torrent_limits(&group);
    assert_eq!(fake.0.lock().unwrap().applied.len(), 1);
    // Nothing is torn down to change a cap.
    assert!(fake.0.lock().unwrap().removed.is_empty());
    assert_eq!(state(&engine, "aa"), JobState::Active);
    assert!(engine.torrent_limits("zz").is_default());
    assert!(engine
        .set_torrent_limits("zz", TorrentLimits::default())
        .is_err());
}

#[test]
fn ratio_only_change_does_not_restart_the_job() {
    let dir = fresh_dir();
    let (mut engine, fake) = engine_in(&dir, 5);
    add(&mut engine, "aa");
    engine
        .set_torrent_limits(
            "aa",
            TorrentLimits {
                down_kbps: 0,
                up_kbps: 0,
                ratio: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(fake.0.lock().unwrap().removed.is_empty());
    assert_eq!(engine.torrent_limits("aa").ratio, 2.0);
}

#[test]
fn limits_persist_across_restart() {
    let dir = fresh_dir();
    {
        let (mut engine, _fake) = engine_in(&dir, 5);
        add(&mut engine, "aa");
        engine
            .set_torrent_limits(
                "aa",
                TorrentLimits {
                    down_kbps: 0,
                    up_kbps: 0,
                    ratio: 1.5,
                    ..Default::default()
                },
            )
            .unwrap();
        engine.save_all().unwrap();
    }
    let (mut engine, _fake) = engine_in(&dir, 5);
    engine.load_resumes().unwrap();
    assert_eq!(engine.torrent_limits("aa").ratio, 1.5);
}

/// Fake whose stats report a finished download so the ratio goal can fire.
struct Finished(Fake);

impl Backend for Finished {
    type Handle = usize;
    fn add_torrent(&mut self, h: &str) -> Result<usize, EngineError> {
        self.0.add_torrent(h)
    }
    fn restore_torrent(&mut self, h: &str, r: &[u8]) -> Result<usize, EngineError> {
        self.0.restore_torrent(h, r)
    }
    fn pause_torrent(&mut self, h: &usize) -> Result<(), EngineError> {
        self.0.pause_torrent(h)
    }
    fn resume_torrent(&mut self, h: &usize) -> Result<(), EngineError> {
        self.0.resume_torrent(h)
    }
    fn remove_torrent(&mut self, h: &usize) -> Result<(), EngineError> {
        self.0.remove_torrent(h)
    }
    fn set_peer_limit(&mut self, _h: &usize, _l: u32) {}
    fn set_output_dir(&mut self, _i: &str, _d: String) {}
    fn source_data(&self, _i: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_list(&self, _h: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
        None
    }
    fn current_only(&self, _h: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _h: &usize, _o: &std::collections::HashSet<usize>) {}
    fn current_priorities(&self, _h: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _h: &usize, _o: &[usize]) {}
    fn resolve_files(
        &self,
        _l: &str,
    ) -> Result<Vec<pixeltorrent::peersession::ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn stats(&self, _h: &usize) -> TorrentStats {
        let size = self.0 .0.lock().unwrap().size;
        TorrentStats {
            size_bytes: size,
            downloaded_bytes: size,
            ..Default::default()
        }
    }
    fn session_uploaded(&self, h: &usize) -> u64 {
        self.0.session_uploaded(h)
    }
    fn resume_data(&self, _h: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn peer_rows(&self, _h: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _h: &usize) -> Vec<u64> {
        Vec::new()
    }
}

#[test]
fn per_torrent_ratio_overrides_the_global_goal() {
    let dir = fresh_dir();
    let fake = Fake::new();
    let mut engine = Engine::new(
        Finished(fake.clone()),
        Store::open(&dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    // No global goal; aa has its own goal of 1.0 (1000 bytes uploaded).
    for id in ["aa", "bb"] {
        engine
            .add(id.to_owned(), id.to_owned(), String::new())
            .unwrap();
    }
    engine
        .set_torrent_limits(
            "aa",
            TorrentLimits {
                down_kbps: 0,
                up_kbps: 0,
                ratio: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
    fake.0.lock().unwrap().uploaded = 500;
    engine.tick_elapsed(1);
    let st = |e: &Engine<Finished>, id: &str| e.jobs().iter().find(|j| j.id == id).unwrap().state;
    assert_eq!(st(&engine, "aa"), JobState::Done);
    fake.0.lock().unwrap().uploaded = 1000;
    engine.take_completions();
    engine.tick_elapsed(1);
    assert_eq!(st(&engine, "aa"), JobState::Paused, "goal met stops aa");
    assert_eq!(
        st(&engine, "bb"),
        JobState::Done,
        "no goal: bb keeps seeding"
    );
}

#[test]
fn limits_popup_text_is_validated() {
    use pixeltorrent::commands;
    let dir = fresh_dir();
    let (mut engine, _fake) = engine_in(&dir, 5);
    add(&mut engine, "aa");
    let ok = commands::set_job_limits(&mut engine, "aa", " 200 ", "", "1.5").unwrap();
    assert_eq!((ok.down_kbps, ok.up_kbps, ok.ratio), (200, 0, 1.5));
    for (d, u, r) in [
        ("abc", "", ""),
        ("", "-1", ""),
        ("", "", "nan"),
        ("", "", "-2"),
        ("", "", "5000"),
    ] {
        assert!(
            commands::set_job_limits(&mut engine, "aa", d, u, r).is_err(),
            "{d:?} {u:?} {r:?}"
        );
    }
    // Rejected input leaves the earlier values alone.
    assert_eq!(engine.torrent_limits("aa").down_kbps, 200);
    // Blank everything clears the override.
    commands::set_job_limits(&mut engine, "aa", "", "", "").unwrap();
    assert!(engine.torrent_limits("aa").is_default());
    assert!(commands::set_job_limits(&mut engine, "zz", "1", "", "").is_err());
}

#[test]
fn background_form_is_validated_and_keeps_timestamps() {
    use pixeltorrent::commands::{self, QuietInput};
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut s = pixeltorrent::store::Settings::default();
    s.quiet.blocklist_updated_at = 77;
    store.save_settings(&s).unwrap();
    let good = QuietInput {
        notify_complete: false,
        disk_guard: true,
        disk_min_mb: "512".into(),
        stall_minutes: "10".into(),
        smart_queue: false,
        blocklist_update_days: "3".into(),
        minimize_to_tray: true,
        keep_awake: true,
        offer_copied_magnets: true,
        ..Default::default()
    };
    let saved = commands::apply_quiet(&store, &good).unwrap();
    assert_eq!(saved.quiet.disk_min_mb, 512);
    assert!(saved.quiet.keep_awake);
    assert_eq!(saved.quiet.stall_secs(), 600);
    assert!(saved.quiet.minimize_to_tray && !saved.quiet.notify_complete);
    assert!(saved.quiet.offer_copied_magnets);
    // Reading the clipboard is off until it is turned on.
    assert!(!pixeltorrent::quiet::QuietPrefs::default().offer_copied_magnets);
    assert_eq!(saved.quiet.blocklist_updated_at, 77);
    for (mb, days) in [("x", "3"), ("512", "0"), ("512", "400"), ("512", "x")] {
        let bad = QuietInput {
            disk_min_mb: mb.into(),
            blocklist_update_days: days.into(),
            ..good.clone()
        };
        assert!(commands::apply_quiet(&store, &bad).is_err(), "{mb} {days}");
    }
    for minutes in ["", "x", "1441"] {
        let bad = QuietInput {
            stall_minutes: minutes.into(),
            smart_queue: false,
            ..good.clone()
        };
        assert!(commands::apply_quiet(&store, &bad).is_err(), "{minutes}");
    }
    assert_eq!(store.load_settings().unwrap().quiet.disk_min_mb, 512);
}

#[test]
fn a_speed_cap_is_applied_again_after_every_resume() {
    for (downloaded, running) in [(0, JobState::Active), (1000, JobState::Done)] {
        let dir = fresh_dir();
        let (mut engine, fake) = engine_in(&dir, 5);
        fake.0.lock().unwrap().downloaded = downloaded;
        add(&mut engine, "aa");
        engine.tick_elapsed(1);
        assert_eq!(state(&engine, "aa"), running);
        let cap = TorrentLimits {
            down_kbps: 100,
            ..Default::default()
        };
        engine.set_torrent_limits("aa", cap).unwrap();
        let group = BTreeMap::new();
        engine.apply_torrent_limits(&group);

        // The backend makes a new, unlimited limiter for a resumed torrent.
        engine.pause("aa").unwrap();
        engine.resume("aa").unwrap();
        engine.apply_torrent_limits(&group);

        assert_eq!(state(&engine, "aa"), running);
        let applied = fake.0.lock().unwrap().applied.clone();
        assert_eq!(applied, vec![(1, 100, 0), (1, 100, 0)]);
    }
}
