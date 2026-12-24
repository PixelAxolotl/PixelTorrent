#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, FileInfo, PeerRow};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(300);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-s2-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct DetailFake {
    peers: Vec<PeerRow>,
    files: Option<Vec<ListedFile>>,
    progress: Vec<u64>,
    only: Option<Vec<usize>>,
    only_calls: Vec<HashSet<usize>>,
    fail_add: bool,
}

impl Backend for DetailFake {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        if self.fail_add {
            return Err(EngineError::Backend("no metadata".to_owned()));
        }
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
        self.files.clone()
    }
    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        self.only.clone()
    }
    fn set_only_files(&mut self, _handle: &usize, only: &HashSet<usize>) {
        self.only_calls.push(only.clone());
    }
    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}
    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn stats(&self, _handle: &usize) -> pixeltorrent::engine::TorrentStats {
        pixeltorrent::engine::TorrentStats::default()
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        self.peers.clone()
    }
    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        self.progress.clone()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }
}

fn engine_with(fake: DetailFake) -> Engine<DetailFake> {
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

fn two_files() -> Vec<ListedFile> {
    vec![
        ListedFile {
            index: 0,
            path: "a.mkv".to_owned(),
            len: 1000,
        },
        ListedFile {
            index: 1,
            path: "b.srt".to_owned(),
            len: 500,
        },
    ]
}

#[test]
fn peer_rows_empty_without_live_state() {
    let mut engine = engine_with(DetailFake::default());
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    assert!(engine.peer_rows("aa").unwrap().is_empty());
}

#[test]
fn peer_rows_unknown_id_errors() {
    let engine = engine_with(DetailFake::default());
    assert!(matches!(
        engine.peer_rows("nope"),
        Err(EngineError::UnknownId(_))
    ));
}

#[test]
fn file_progress_clamped_to_file_list() {
    let fake = DetailFake {
        files: Some(two_files()),
        // Longer than the file list, over-full values: must clamp, never panic.
        progress: vec![1000, 9999, 5, 7, 9],
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    let details: Vec<FileInfo> = engine.file_details("aa").unwrap();
    assert_eq!(details.len(), 2);
    assert!((details[0].progress - 1.0).abs() < f32::EPSILON);
    assert!((details[1].progress - 1.0).abs() < f32::EPSILON);
    assert!(details.iter().all(|f| f.included));
}

#[test]
fn file_details_unresolved_magnet_is_empty() {
    let mut engine = engine_with(DetailFake::default());
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    assert!(engine.file_details("aa").unwrap().is_empty());
}

#[test]
fn cannot_exclude_last_included_file() {
    let fake = DetailFake {
        files: Some(vec![ListedFile {
            index: 0,
            path: "only.mkv".to_owned(),
            len: 100,
        }]),
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    assert!(engine.set_file_enabled("aa", 0, false).is_err());
    // Still fully included afterwards.
    assert!(engine.file_details("aa").unwrap()[0].included);
}

#[test]
fn toggle_forwards_to_backend_and_persists() {
    let fake = DetailFake {
        files: Some(vec![
            ListedFile {
                index: 0,
                path: "a.mkv".to_owned(),
                len: 100,
            },
            ListedFile {
                index: 1,
                path: "b.mkv".to_owned(),
                len: 100,
            },
            ListedFile {
                index: 2,
                path: "c.mkv".to_owned(),
                len: 100,
            },
        ]),
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    engine.set_file_enabled("aa", 1, false).unwrap();
    assert_eq!(engine.backend().only_calls, vec![HashSet::from([0, 2])]);
    let details = engine.file_details("aa").unwrap();
    // Backend fake still reports only=None, but the pending set applies.
    assert!(details[0].included && !details[1].included && details[2].included);
}

#[test]
fn details_unknown_id_errors() {
    let engine = engine_with(DetailFake::default());
    assert!(matches!(
        engine.details("nope"),
        Err(EngineError::UnknownId(_))
    ));
    let err = pixeltorrent::commands::details_job(&engine, "nope").unwrap_err();
    assert_eq!(err.code, "not_found");
}

#[test]
fn details_unresolved_magnet_shows_name_only() {
    let fake = DetailFake {
        files: Some(two_files()),
        fail_add: true,
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "waiting-name".to_owned(), String::new())
        .unwrap();
    let d = engine.details("aa").unwrap();
    assert_eq!(d.job.name, "waiting-name");
    assert!(d.peers.is_empty());
    assert!(d.files.is_empty());
    assert_eq!(d.uploaded_total, 0);
}

#[test]
fn details_resolved_job_has_peers_files_and_save_dir() {
    use pixeltorrent::engine::PeerRow;
    let fake = DetailFake {
        files: Some(two_files()),
        progress: vec![500, 500],
        peers: vec![PeerRow {
            addr: "1.2.3.4:6881".to_owned(),
            country: "-".to_owned(),
            client: "qb".to_owned(),
            downloaded_bytes: 10,
            uploaded_bytes: 20,
            port: 6881,
            connection: "BT".to_owned(),
            flags: "U D".to_owned(),
        }],
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "job".to_owned(), "/tmp/dl".to_owned())
        .unwrap();
    let d = engine.details("aa").unwrap();
    assert_eq!(d.peers.len(), 1);
    assert_eq!(d.files.len(), 2);
    assert!((d.files[0].progress - 0.5).abs() < f32::EPSILON);
    assert_eq!(d.save_dir, "/tmp/dl");
}

#[test]
fn details_resolve_from_jobs_row_after_rebuild() {
    let mut engine = engine_with(DetailFake::default());
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    // UI flow: take the id from a row of the jobs model, rebuild the model,
    // then resolve details for the still-selected id.
    let rows = engine.jobs();
    assert_eq!(rows.len(), 1);
    let id = rows[0].id.clone();
    let rebuilt = engine.jobs();
    assert!(rebuilt.iter().any(|j| j.id == id));
    let d = pixeltorrent::commands::details_job(&engine, &id).unwrap();
    assert_eq!(d.job.name, "job");
}

#[test]
fn toggle_file_through_command_marks_excluded() {
    let fake = DetailFake {
        files: Some(two_files()),
        ..Default::default()
    };
    let mut engine = engine_with(fake);
    engine
        .add("aa".into(), "job".to_owned(), String::new())
        .unwrap();
    pixeltorrent::commands::set_file_enabled(&mut engine, "aa", 0, false).unwrap();
    let details = engine.file_details("aa").unwrap();
    assert!(!details[0].included && details[1].included);
}
