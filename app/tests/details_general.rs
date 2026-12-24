#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{
    display_wasted, downsample_pieces, format_duration_secs, popularity, Backend, Engine,
    EngineCaps, EngineError, JobState, PieceBitfield, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(500);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-dg-test-{n}-{}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct GeneralFake {
    stats: TorrentStats,
    pieces: Option<PieceBitfield>,
}

impl Backend for GeneralFake {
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
    fn stats(&self, _handle: &usize) -> TorrentStats {
        self.stats.clone()
    }
    fn have_pieces(&self, _handle: &usize) -> Option<PieceBitfield> {
        self.pieces.clone()
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

fn engine_with(fake: GeneralFake) -> Engine<GeneralFake> {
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
fn downsample_empty_and_zero_buckets() {
    assert!(downsample_pieces(&[], 400).is_empty());
    assert!(downsample_pieces(&[true, false], 0).is_empty());
}

#[test]
fn downsample_fewer_pieces_than_buckets_stretches_them() {
    let out = downsample_pieces(&[true, false], 4);
    assert_eq!(out, vec![1.0, 1.0, 0.0, 0.0]);
    // A finished 46-piece torrent fills the whole 400-cell bar.
    assert_eq!(downsample_pieces(&[true; 46], 400), vec![1.0; 400]);
}

#[test]
fn downsample_partial_buckets_are_fractions() {
    // 4 pieces into 2 buckets: first half full, second half half-full.
    let out = downsample_pieces(&[true, true, true, false], 2);
    assert_eq!(out, vec![1.0, 0.5]);
}

#[test]
fn downsample_all_full_and_all_empty() {
    assert_eq!(downsample_pieces(&[true; 8], 4), vec![1.0; 4]);
    assert_eq!(downsample_pieces(&[false; 8], 4), vec![0.0; 4]);
}

#[test]
fn format_duration_secs_units() {
    assert_eq!(format_duration_secs(0), "0s");
    assert_eq!(format_duration_secs(45), "45s");
    assert_eq!(format_duration_secs(75), "1m 15s");
    assert_eq!(format_duration_secs(5 * 3600 + 30 * 60), "5h 30m");
    assert_eq!(format_duration_secs(3 * 86_400 + 4 * 3600), "3d 4h");
}

#[test]
fn tick_accumulates_time_active_and_downloads() {
    let mut engine = engine_with(GeneralFake {
        stats: TorrentStats {
            size_bytes: 10_000,
            downloaded_bytes: 1_000,
            down_speed: 100,
            up_speed: 50,
            peers: 3,
            seeds: 1,
            peers_seen: 7,
            ..Default::default()
        },
        ..Default::default()
    });
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    for received in [100, 200, 300] {
        engine.backend_mut().stats.fetched_bytes = received;
        engine.tick_elapsed(1);
    }
    let d = engine.details("aa").unwrap();
    assert_eq!(d.active_secs, 3);
    assert_eq!(d.seeded_secs, 0);
    assert_eq!(d.downloaded_session, 300);
    assert_eq!(d.downloaded_total, 300);
    assert_eq!(d.seeds, 1);
    assert_eq!(d.peers_seen, 7);
    assert_eq!(d.completed_at, None);
    assert_eq!(d.pieces, None);
}

#[test]
fn tick_marks_done_and_seeds() {
    let mut engine = engine_with(GeneralFake {
        stats: TorrentStats {
            size_bytes: 1000,
            downloaded_bytes: 1000,
            ..Default::default()
        },
        pieces: Some(PieceBitfield {
            have: vec![true, true],
            piece_length: 512,
        }),
    });
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick_elapsed(1);
    engine.tick_elapsed(1);
    let d = engine.details("aa").unwrap();
    assert_eq!(d.job.state, pixeltorrent::engine::JobState::Done);
    assert_eq!(d.active_secs, 2);
    assert_eq!(d.seeded_secs, 2);
    assert!(d.completed_at.is_some());
    let pieces = d.pieces.expect("pieces");
    assert_eq!(pieces.have, vec![true, true]);
    assert_eq!(pieces.piece_length, 512);
}

#[test]
fn tick_elapsed_scales_accrual_and_clamps_sleep_gaps() {
    let mut engine = engine_with(GeneralFake {
        stats: TorrentStats {
            size_bytes: 10_000,
            downloaded_bytes: 1_000,
            down_speed: 100,
            ..Default::default()
        },
        ..Default::default()
    });
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    // A 3s gap accrues 3s of active time; downloads are what arrived.
    engine.backend_mut().stats.fetched_bytes = 300;
    engine.tick_elapsed(3);
    let d = engine.details("aa").unwrap();
    assert_eq!(d.active_secs, 3);
    assert_eq!(d.downloaded_session, 300);
    assert_eq!(d.downloaded_total, 300);
    // A sleep-length gap clamps instead of crediting hours of seeding.
    engine.backend_mut().stats.fetched_bytes = 1300;
    engine.tick_elapsed(3600);
    let d = engine.details("aa").unwrap();
    assert_eq!(d.active_secs, 13);
    assert_eq!(d.downloaded_total, 1300);
    // A zero gap (first/rapid tick) accrues nothing.
    engine.tick_elapsed(0);
    let d = engine.details("aa").unwrap();
    assert_eq!(d.active_secs, 13);
    assert_eq!(d.downloaded_total, 1300);
}

#[test]
fn display_wasted_hidden_while_actively_downloading() {
    assert_eq!(display_wasted(JobState::Active, 1234), None);
    assert_eq!(display_wasted(JobState::Done, 1234), Some(1234));
    assert_eq!(display_wasted(JobState::Paused, 1234), Some(1234));
    assert_eq!(display_wasted(JobState::Queued, 0), Some(0));
}

#[test]
fn popularity_needs_a_minute_and_divides_by_months() {
    assert_eq!(popularity(3.0, 0), None);
    assert_eq!(popularity(3.0, 59), None);
    // One 30-day month of activity: popularity equals the ratio.
    assert_eq!(popularity(2.0, 2_592_000), Some(2.0));
    // Half a month doubles it.
    assert_eq!(popularity(2.0, 1_296_000), Some(4.0));
}

#[test]
fn wasted_bytes_reach_details() {
    let mut engine = engine_with(GeneralFake {
        stats: TorrentStats {
            size_bytes: 10_000,
            downloaded_bytes: 1_000,
            wasted_bytes: 1234,
            ..Default::default()
        },
        ..Default::default()
    });
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick_elapsed(1);
    assert_eq!(engine.details("aa").unwrap().wasted_bytes, 1234);
}

#[test]
fn time_active_survives_save_load() {
    let dir = fresh_dir();
    let mut engine = Engine::new(
        GeneralFake {
            stats: TorrentStats {
                size_bytes: 10_000,
                downloaded_bytes: 1_000,
                fetched_bytes: 200,
                ..Default::default()
            },
            ..Default::default()
        },
        Store::open(dir.clone()).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.tick_elapsed(1);
    engine.tick_elapsed(1);
    engine.save_all().unwrap();
    let mut engine2 = Engine::new(
        GeneralFake::default(),
        Store::open(dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine2.load_resumes().unwrap();
    // Restored job has no backend handle, so tick cannot advance it; the
    // persisted counters must still be there.
    let d = engine2.details("aa").unwrap();
    assert_eq!(d.active_secs, 2);
    assert_eq!(d.downloaded_total, 200);
}

/// One job over a fake whose received-bytes counter the test drives.
fn downloading(dir: PathBuf) -> Engine<GeneralFake> {
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let fake = GeneralFake {
        stats: TorrentStats {
            size_bytes: 10_000,
            downloaded_bytes: 1_000,
            down_speed: 100,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut engine = Engine::new(fake, Store::open(dir).unwrap(), caps);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine
}

fn receive(engine: &mut Engine<GeneralFake>, total: u64) {
    engine.backend_mut().stats.fetched_bytes = total;
}

fn downloaded(engine: &Engine<GeneralFake>) -> (u64, u64) {
    let d = engine.details("aa").unwrap();
    (d.downloaded_session, d.downloaded_total)
}

#[test]
fn downloaded_is_what_arrived_not_speed_times_time() {
    let mut engine = downloading(fresh_dir());
    // Everything arrived before the first tick could measure a speed.
    receive(&mut engine, 2_900);
    engine.tick_elapsed(1);
    engine.tick_elapsed(1);
    assert_eq!(downloaded(&engine), (2_900, 2_900));
    assert_eq!(engine.jobs()[0].fetched_bytes, 2_900);
}

#[test]
fn bytes_received_since_the_last_tick_survive_a_pause_and_a_restart() {
    let dir = fresh_dir();
    let mut engine = downloading(dir.clone());
    receive(&mut engine, 500);
    engine.tick_elapsed(1);
    receive(&mut engine, 700);
    engine.pause("aa").unwrap();
    // A paused torrent reports nothing; resumed, its count starts over.
    receive(&mut engine, 0);
    engine.tick_elapsed(1);
    engine.resume("aa").unwrap();
    receive(&mut engine, 300);
    engine.tick_elapsed(1);
    assert_eq!(downloaded(&engine), (1_000, 1_000));
    receive(&mut engine, 450);
    engine.save_all().unwrap();
    drop(engine);

    let mut engine = downloading_again(dir);
    engine.tick_elapsed(1);
    assert_eq!(downloaded(&engine), (0, 1_150));
}

fn downloading_again(dir: PathBuf) -> Engine<GeneralFake> {
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut engine = Engine::new(GeneralFake::default(), Store::open(dir).unwrap(), caps);
    engine.load_resumes().unwrap();
    engine
}
