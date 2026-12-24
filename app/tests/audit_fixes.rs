// Regression tests for audit findings: flat-mode file targeting/removal and tag cleanup.

use pixeltorrent::commands;
use pixeltorrent::engine::{
    AddOptions, Backend, Engine, EngineCaps, EngineError, FileInfo, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::ContentLayout;
use pixeltorrent::store::Store;
use pixeltorrent::tags::Tags;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent_audit_fixes_{name}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn file(path: &str, included: bool) -> FileInfo {
    FileInfo {
        index: 0,
        name: path.into(),
        size: 1,
        progress: 0.0,
        included,
    }
}

#[test]
fn video_path_in_prefers_own_included_file_over_other_torrent() {
    let dir = temp_dir("video_pick");
    for name in ["bonus.mkv", "other.mp4", "episode.mkv"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let files = vec![
        file("bonus.mkv", false),
        file("other.mp4", false),
        file("episode.mkv", true),
    ];
    let base = dir.to_string_lossy();
    assert_eq!(
        commands::video_path_in(&base, &files),
        Some(dir.join("episode.mkv"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn video_path_in_ignores_non_video_and_falls_back_to_included() {
    let dir = temp_dir("video_pick_text");
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    std::fs::write(dir.join("folder").join("clip.mkv"), b"x").unwrap();
    std::fs::write(dir.join("readme.txt"), b"x").unwrap();
    let files = vec![file("notes.txt", true), file("folder/clip.mkv", true)];
    let base = dir.to_string_lossy();
    assert_eq!(
        commands::video_path_in(&base, &files),
        Some(dir.join("folder").join("clip.mkv"))
    );
    let only_text = vec![file("readme.txt", true)];
    assert!(commands::video_path_in(&base, &only_text).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forget_job_tags_removes_assignments_and_keeps_names() {
    let dir = temp_dir("tags");
    let store = Store::open(dir.join("appdata")).unwrap();
    let mut tags = Tags::default();
    tags.assign("job-a", "anime").unwrap();
    tags.assign("job-a", "archive").unwrap();
    tags.assign("job-b", "anime").unwrap();
    store.save_tags(&tags).unwrap();

    commands::forget_job_tags(&store, "job-a").unwrap();
    let mut loaded = store.load_tags().unwrap();
    assert!(loaded.tags_for("job-a").is_empty());
    assert_eq!(loaded.tags_for("job-b"), vec!["anime".to_string()]);
    assert_eq!(loaded.create("anime").unwrap(), "anime");
    assert_eq!(loaded.create("archive").unwrap(), "archive");
    assert_eq!(loaded.names, vec!["anime", "archive"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct FileBackend {
    files: HashMap<String, Vec<ListedFile>>,
    sources: HashMap<String, Vec<u8>>,
}

impl Backend for FileBackend {
    type Handle = String;

    fn add_torrent(&mut self, infohash: &str) -> Result<String, EngineError> {
        Ok(infohash.to_owned())
    }
    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<String, EngineError> {
        Ok(infohash.to_owned())
    }
    fn pause_torrent(&mut self, _handle: &String) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _handle: &String) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _handle: &String) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _handle: &String, _limit: u32) {}
    fn stats(&self, _handle: &String) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, _handle: &String) -> Vec<u8> {
        b"null".to_vec()
    }
    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}
    fn file_list(&self, handle: &String) -> Option<Vec<ListedFile>> {
        self.files.get(handle).cloned()
    }
    fn current_only(&self, _handle: &String) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _handle: &String, _only: &HashSet<usize>) {}
    fn current_priorities(&self, _handle: &String) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _handle: &String, _order: &[usize]) {}
    fn peer_rows(&self, _handle: &String) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _handle: &String) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _handle: &String) -> u64 {
        0
    }
    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
    }
    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
}

#[test]
fn remove_flat_job_with_delete_data_deletes_only_its_files() {
    let dir = temp_dir("flat_remove");
    let save = dir.join("save");
    std::fs::create_dir_all(save.join("sub")).unwrap();
    let own_root = save.join("own.mkv");
    let own_nested = save.join("sub").join("nested.mkv");
    let other = save.join("other.mkv");
    std::fs::write(&own_root, b"own").unwrap();
    std::fs::write(&own_nested, b"nested").unwrap();
    std::fs::write(&other, b"other").unwrap();

    const ID: &str = "0123456789abcdef0123456789abcdef01234567";
    let mut backend = FileBackend::default();
    backend.files.insert(
        ID.to_owned(),
        vec![
            ListedFile {
                index: 0,
                path: "own.mkv".into(),
                len: 3,
            },
            ListedFile {
                index: 1,
                path: "sub/nested.mkv".into(),
                len: 6,
            },
        ],
    );
    let store = Store::open(dir.join("appdata")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 1,
    };
    let mut engine = Engine::new(backend, store, caps);
    engine
        .add_with_options(
            ID.to_owned(),
            "job".into(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                ..Default::default()
            },
        )
        .unwrap();
    let details = engine.details(ID).unwrap();
    assert!(details.flat);
    assert_eq!(details.files.len(), 2);

    engine.remove(ID, true).expect("flat remove should succeed");
    assert!(!own_root.exists());
    assert!(!own_nested.exists());
    assert!(other.exists(), "another torrent's file must survive");
    assert!(!save.join("sub").exists(), "empty own subfolder pruned");
    let _ = std::fs::remove_dir_all(&dir);
}

fn torrent_bytes_named(name: &str) -> Vec<u8> {
    let mut v = format!(
        "d8:announce8:http://x4:infod6:lengthi1e4:name{}:{}12:piece lengthi16384e6:pieces20:",
        name.len(),
        name
    )
    .into_bytes();
    v.extend_from_slice(&[0u8; 20]);
    v.extend_from_slice(b"ee");
    v
}

#[test]
fn flat_remove_without_handle_keeps_files_it_never_downloaded() {
    let dir = temp_dir("flat_no_handle");
    let save = dir.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("x.txt"), b"hello").unwrap();
    std::fs::write(save.join("keep.txt"), b"keep").unwrap();

    const ID: &str = "1111111111111111111111111111111111111111";
    let mut backend = FileBackend::default();
    backend.sources.insert(
        ID.to_owned(),
        pixeltorrent::peersession::encode_source(
            &pixeltorrent::peersession::Source::TorrentBytes {
                bytes: torrent_bytes_named("x.txt"),
            },
        ),
    );
    let store = Store::open(dir.join("appdata")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 0,
    };
    let mut engine = Engine::new(backend, store, caps);
    engine
        .add_with_options(
            ID.to_owned(),
            "job".into(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    let note = engine.remove(ID, true).unwrap().expect("a note");
    assert!(note.contains("may not be this torrent's"), "{note}");
    assert!(save.join("x.txt").exists());
    assert!(save.join("keep.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flat_remove_skips_paths_claimed_by_another_job() {
    let dir = temp_dir("flat_shared");
    let save = dir.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("shared.mkv"), b"shared").unwrap();
    std::fs::write(save.join("own.mkv"), b"own").unwrap();

    const A: &str = "2222222222222222222222222222222222222222";
    const B: &str = "3333333333333333333333333333333333333333";
    let mut backend = FileBackend::default();
    backend.files.insert(
        A.to_owned(),
        vec![
            ListedFile {
                index: 0,
                path: "shared.mkv".into(),
                len: 6,
            },
            ListedFile {
                index: 1,
                path: "own.mkv".into(),
                len: 3,
            },
        ],
    );
    backend.files.insert(
        B.to_owned(),
        vec![ListedFile {
            index: 0,
            path: "shared.mkv".into(),
            len: 6,
        }],
    );
    let store = Store::open(dir.join("appdata")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 2,
    };
    let mut engine = Engine::new(backend, store, caps);
    engine
        .add_with_options(
            A.to_owned(),
            A.to_owned(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                ..Default::default()
            },
        )
        .unwrap();
    engine
        .add_import(
            B.to_owned(),
            B.to_owned(),
            save.to_string_lossy().into_owned(),
            Some(".".into()),
            true,
            false,
        )
        .unwrap();
    engine.remove(A, true).unwrap();
    assert!(
        save.join("shared.mkv").exists(),
        "other job still claims it"
    );
    assert!(!save.join("own.mkv").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flat_remove_without_handle_or_source_deletes_nothing() {
    let dir = temp_dir("flat_unknown");
    let save = dir.join("save");
    std::fs::create_dir_all(&save).unwrap();
    const ID: &str = "4444444444444444444444444444444444444444";
    let store = Store::open(dir.join("appdata")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 0,
    };
    let mut engine = Engine::new(FileBackend::default(), store, caps);
    engine
        .add_with_options(
            ID.to_owned(),
            "job".into(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                paused: true,
                ..Default::default()
            },
        )
        .unwrap();
    std::fs::write(save.join("mine.txt"), b"x").unwrap();
    let note = engine.remove(ID, true).unwrap().expect("a note");
    assert!(note.contains("left"), "{note}");
    assert!(engine.jobs().is_empty());
    assert!(save.join("mine.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_nested_import_folder_deletes_its_tree() {
    let dir = temp_dir("nested_import");
    let save = dir.join("save");
    let nested = save.join("Pack").join("Season 1");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("a.bin"), b"x").unwrap();
    const ID: &str = "5555555555555555555555555555555555555555";
    let mut backend = FileBackend::default();
    backend.files.insert(
        ID.to_owned(),
        vec![ListedFile {
            index: 0,
            path: "a.bin".into(),
            len: 1,
        }],
    );
    let store = Store::open(dir.join("appdata")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 1,
    };
    let mut engine = Engine::new(backend, store, caps);
    engine
        .add_import(
            ID.to_owned(),
            "Pack".into(),
            save.to_string_lossy().into_owned(),
            Some("Pack/Season 1".into()),
            true,
            false,
        )
        .unwrap();
    engine.remove(ID, true).unwrap();
    assert!(!nested.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tags_remove_job_is_idempotent() {
    let mut tags = Tags::default();
    tags.assign("job-a", "anime").unwrap();
    assert!(tags.remove_job("job-a"));
    assert!(!tags.remove_job("job-a"));
    assert_eq!(tags.names, vec!["anime"]);
}

#[cfg(windows)]
#[test]
fn flat_remove_refuses_junction_escaping_save_root() {
    let dir = temp_dir("flat_junction");
    let save = dir.join("save");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"keep").unwrap();
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &save.join("junc").to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "junction setup failed");

    const ID: &str = "6666666666666666666666666666666666666666";
    let mut backend = FileBackend::default();
    backend.files.insert(
        ID.to_owned(),
        vec![ListedFile {
            index: 0,
            path: "junc/secret.txt".into(),
            len: 4,
        }],
    );
    let store = Store::open(dir.join("appdata")).unwrap();
    let mut engine = Engine::new(
        backend,
        store,
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 1,
        },
    );
    engine
        .add_with_options(
            ID.to_owned(),
            "job".into(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                layout: ContentLayout::NoSubfolder,
                ..Default::default()
            },
        )
        .unwrap();
    // The file resolves outside the save root, so the delete reports an
    // error and must not remove the target.
    assert!(engine.remove(ID, true).is_err());
    assert!(
        outside.join("secret.txt").exists(),
        "file outside the save root must survive"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn folder_remove_refuses_junction_escape() {
    let dir = temp_dir("dir_junction");
    let save = dir.join("save");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"keep").unwrap();
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &save.join("Pack").to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "junction setup failed");

    const ID: &str = "7777777777777777777777777777777777777777";
    let store = Store::open(dir.join("appdata")).unwrap();
    let mut engine = Engine::new(
        FileBackend::default(),
        store,
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 1,
        },
    );
    engine
        .add_import(
            ID.to_owned(),
            "Pack".into(),
            save.to_string_lossy().into_owned(),
            Some("Pack".into()),
            true,
            false,
        )
        .unwrap();
    engine.remove(ID, true).unwrap();
    assert!(
        outside.join("secret.txt").exists(),
        "junction target must not be deleted"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
