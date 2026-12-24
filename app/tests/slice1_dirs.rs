#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{dialog_start_dir, resolve_save_dir};
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, EngineError, TorrentStats};
use pixeltorrent::store::ContentLayout;
use pixeltorrent::store::{Settings, Store};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-slice1-{}-{}", std::process::id(), id));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct DirBackend {
    pub dirs: HashMap<String, String>,
    pub sources: HashMap<String, Vec<u8>>,
}

impl Backend for DirBackend {
    type Handle = ();

    fn add_torrent(&mut self, _infohash: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn restore_torrent(&mut self, _infohash: &str, _resume: &[u8]) -> Result<(), EngineError> {
        Ok(())
    }
    fn pause_torrent(&mut self, _handle: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _handle: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _handle: &()) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _handle: &(), _limit: u32) {}
    fn stats(&self, _handle: &()) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, _handle: &()) -> Vec<u8> {
        b"null".to_vec()
    }
    fn set_output_dir(&mut self, infohash: &str, dir: String) {
        self.dirs.insert(infohash.to_owned(), dir);
    }

    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
    }

    fn file_list(&self, _handle: &()) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
        None
    }
    fn current_only(&self, _handle: &()) -> Option<Vec<usize>> {
        None
    }

    fn set_only_files(&mut self, _handle: &(), _only: &std::collections::HashSet<usize>) {}

    fn current_priorities(&self, _handle: &()) -> Option<Vec<usize>> {
        None
    }

    fn set_file_priorities(&mut self, _handle: &(), _order: &[usize]) {}

    fn peer_rows(&self, _handle: &()) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &()) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &()) -> u64 {
        0
    }

    fn resolve_files(
        &self,
        _link: &str,
    ) -> Result<Vec<pixeltorrent::peersession::ListedFile>, pixeltorrent::engine::EngineError> {
        Err(pixeltorrent::engine::EngineError::Backend(
            "unimplemented".to_owned(),
        ))
    }
}

fn caps() -> EngineCaps {
    EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    }
}

fn caps_one_active() -> EngineCaps {
    EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 1,
    }
}

const ID: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn resolve_uses_override_then_save_path_and_dialog_starts_at_last_used() {
    let s = Settings {
        save_path: "g".into(),
        last_used_dir: "l".into(),
        ..Default::default()
    };
    assert_eq!(resolve_save_dir(&s, Some("o")), "o");
    assert_eq!(resolve_save_dir(&s, None), "g");
    assert_eq!(dialog_start_dir(&s), "l");
    let s2 = Settings {
        save_path: "g".into(),
        ..Default::default()
    };
    assert_eq!(resolve_save_dir(&s2, None), "g");
    assert_eq!(dialog_start_dir(&s2), "g");
}

#[test]
fn add_stores_output_dir_and_remove_uses_it() {
    let base = fresh_dir();
    let save_path = base.join("global");
    let out_dir = base.join("picked");
    std::fs::create_dir_all(save_path.join("jobname")).unwrap();
    std::fs::create_dir_all(out_dir.join("jobname")).unwrap();
    let store = Store::open(base.join("store")).unwrap();
    let mut engine = Engine::new(DirBackend::default(), store, caps());
    engine
        .add(
            ID.to_owned(),
            "jobname".to_owned(),
            out_dir.to_string_lossy().into_owned(),
        )
        .unwrap();
    engine.remove(ID, true).unwrap();
    assert!(!out_dir.join("jobname").exists());
    assert!(save_path.join("jobname").exists());
}

#[test]
fn duplicate_add_keeps_original_dir() {
    let base = fresh_dir();
    let store = Store::open(base.join("store")).unwrap();
    let mut engine = Engine::new(DirBackend::default(), store, caps());
    engine
        .add(ID.to_owned(), "n".to_owned(), "d1".to_owned())
        .unwrap();
    assert!(matches!(
        engine.add(ID.to_owned(), "n".to_owned(), "d2".to_owned()),
        Err(EngineError::Duplicate(_))
    ));
    assert_eq!(
        engine.backend().dirs.get(ID).map(String::as_str),
        Some("d1")
    );
}

#[test]
fn save_all_persists_queued_jobs_for_restart() {
    let base = fresh_dir();
    let store = Store::open(base.join("store")).unwrap();
    let mut backend = DirBackend::default();
    backend.sources.insert(
        ID.to_owned(),
        pixeltorrent::peersession::encode_source(&pixeltorrent::peersession::Source::Magnet {
            link: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_owned(),
        }),
    );
    let mut engine = Engine::new(backend, store, caps_one_active());
    let blocker = "1111111111111111111111111111111111111111";
    engine
        .add(blocker.to_owned(), "blocker".to_owned(), String::new())
        .unwrap();
    engine
        .add(ID.to_owned(), "jobname".to_owned(), String::new())
        .unwrap();
    assert_eq!(
        engine.jobs().iter().find(|j| j.id == ID).unwrap().state,
        pixeltorrent::engine::JobState::Queued
    );
    engine.save_all().unwrap();
    let bytes = std::fs::read(
        base.join("store")
            .join("resumes")
            .join(format!("{ID}.json")),
    )
    .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["name"], "jobname");
    assert!(value["backend"].is_object());
}

#[test]
fn flat_add_uses_dot_folder_and_persists_it() {
    let base = fresh_dir();
    let store = Store::open(base.join("store")).unwrap();
    let mut backend = DirBackend::default();
    backend.sources.insert(ID.to_owned(), b"null".to_vec());
    let mut engine = Engine::new(backend, store, caps_one_active());
    engine
        .add_with_options(
            ID.to_owned(),
            "job.name".to_owned(),
            "D".to_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(engine.details(ID).unwrap().content_dir, "D");
    engine.save_all().unwrap();
    let bytes = std::fs::read(
        base.join("store")
            .join("resumes")
            .join(format!("{ID}.json")),
    )
    .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["folder"], ".");
}

#[test]
fn legacy_resume_without_dir_falls_back_to_save_path() {
    let base = fresh_dir();
    let save_path = base.join("global");
    std::fs::create_dir_all(save_path.join("jobname")).unwrap();
    let store = Store::open(base.join("store")).unwrap();
    store
        .save_settings(&Settings {
            save_path: save_path.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
    store
        .save_resume(ID, br#"{"name":"jobname","backend":null}"#)
        .unwrap();
    let mut engine = Engine::new(DirBackend::default(), store, caps());
    engine.load_resumes().unwrap();
    engine.remove(ID, true).unwrap();
    assert!(!save_path.join("jobname").exists());
}
