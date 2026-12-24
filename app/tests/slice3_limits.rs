#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, JobState, TorrentStats};
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(400);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-s3-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[test]
fn caps_round_trip_and_validation() {
    // Defaults are unlimited/off.
    let d = Settings::default();
    assert_eq!(d.down_cap_kbps, 0);
    assert_eq!(d.up_cap_kbps, 0);

    // Round trip with caps set.
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let s = Settings {
        down_cap_kbps: 500,
        up_cap_kbps: 100,
        share_ratio: 2.0,
        ..Default::default()
    };
    store.save_settings(&s).unwrap();
    let back = store.load_settings().unwrap();
    assert_eq!(back.down_cap_kbps, 500);
    assert_eq!(back.up_cap_kbps, 100);
    assert!((back.share_ratio - 2.0).abs() < f32::EPSILON);

    // Validation: over the max rejected.
    let bad = Settings {
        down_cap_kbps: 1_000_001,
        ..Default::default()
    };
    let err = pixeltorrent::commands::save_settings(&store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    let bad = Settings {
        up_cap_kbps: 1_000_001,
        ..Default::default()
    };
    assert_eq!(
        pixeltorrent::commands::save_settings(&store, &bad)
            .unwrap_err()
            .code,
        "bad_settings"
    );
    let bad = Settings {
        share_ratio: -1.0,
        ..Default::default()
    };
    assert_eq!(
        pixeltorrent::commands::save_settings(&store, &bad)
            .unwrap_err()
            .code,
        "bad_settings"
    );
    // Max allowed passes validation (save itself may fail on paths; only
    // validation matters here — use a valid save path).
    let ok = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        down_cap_kbps: 1_000_000,
        up_cap_kbps: 1_000_000,
        share_ratio: 100.0,
        ..Default::default()
    };
    pixeltorrent::commands::save_settings(&store, &ok).unwrap();

    // Old settings files without the new keys still load.
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"","poll_secs":300}"#,
    )
    .unwrap();
    let legacy = Store::open(&dir).unwrap().load_settings().unwrap();
    assert_eq!(legacy.down_cap_kbps, 0);
    assert_eq!(legacy.share_ratio, 0.0);
}

#[derive(Default)]
struct RatioFake {
    uploaded: u64,
    size: u64,
    downloaded: u64,
    pause_calls: Vec<usize>,
}

impl Backend for RatioFake {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        Ok(0)
    }
    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }
    fn pause_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.pause_calls.push(*handle);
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
        TorrentStats {
            size_bytes: self.size,
            downloaded_bytes: self.downloaded,
            ..Default::default()
        }
    }
    fn session_uploaded(&self, _handle: &usize) -> u64 {
        self.uploaded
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

fn ratio_engine(fake: RatioFake) -> Engine<RatioFake> {
    Engine::new(
        fake,
        Store::open(fresh_dir()).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    )
}

#[test]
fn uploaded_accumulates_into_envelope_while_done() {
    let mut engine = ratio_engine(RatioFake {
        size: 100,
        downloaded: 100,
        uploaded: 30,
        ..Default::default()
    });
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick();
    assert_eq!(engine.details("aa").unwrap().uploaded_total, 30);
    engine.backend_mut().uploaded = 70;
    engine.tick();
    assert_eq!(engine.details("aa").unwrap().uploaded_total, 70);
}

#[test]
fn pauses_once_when_goal_met_and_stays_paused() {
    let mut engine = ratio_engine(RatioFake {
        size: 100,
        downloaded: 100,
        uploaded: 250,
        ..Default::default()
    });
    engine.set_share_ratio(2.0);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
    engine.tick();
    engine.tick();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
    assert_eq!(engine.backend().pause_calls.len(), 1);
}

#[test]
fn zero_size_torrent_is_exempt_from_goal() {
    let mut engine = ratio_engine(RatioFake {
        size: 0,
        downloaded: 0,
        uploaded: 9999,
        ..Default::default()
    });
    engine.set_share_ratio(1.0);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick();
    assert_eq!(engine.jobs()[0].state, JobState::Active);
}

#[test]
fn disabling_goal_never_auto_resumes() {
    let mut engine = ratio_engine(RatioFake {
        size: 100,
        downloaded: 100,
        uploaded: 250,
        ..Default::default()
    });
    engine.set_share_ratio(2.0);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
    engine.set_share_ratio(0.0);
    engine.tick();
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
}
