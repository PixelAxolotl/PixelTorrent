//! No torrent shares a folder with the library: now or before, by name or link.

use pixeltorrent::commands::{save_settings, LocationMode};
use pixeltorrent::engine::{AddOptions, Engine, EngineCaps, JobState};
use pixeltorrent::history::{EpisodeHistory, EpisodeRecord};
use pixeltorrent::library_folders::{choose, refuse, LibraryFolders};
use pixeltorrent::organize::{add_finished, Finished};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::reattach::{locate_removed, silence_drive_for_test, wake_drive_for_test};
use pixeltorrent::store::{ContentLayout, Settings, Store};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[path = "common/disk.rs"]
mod disk;
use disk::{link_dir, torrent_in_order, wait_until};
#[path = "common/location.rs"]
mod location;
use location::set_location;
#[path = "common/temp.rs"]
mod temp;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct World {
    base: PathBuf,
    store: Store,
    engine: Mutex<Engine<PeerSession>>,
    hash: String,
    torrent: Vec<u8>,
}

const FILE: &str = "My.Show.S01E02.mkv";

impl World {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-libfolders-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        temp::prepare(&base);
        for dir in ["save", "library", "other"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let store = Store::open(base.join("store")).unwrap();
        let settings = Settings {
            save_path: text(&base.join("save")),
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(base.join("default"), config).unwrap();
        let (torrent, hash) = torrent_in_order(&[(FILE, vec![7; 20_000])], None);
        let bytes = torrent.clone();
        backend.remember_source(&hash, Source::TorrentBytes { bytes });
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        Self {
            engine: Mutex::new(Engine::new(backend, store.clone(), caps)),
            base,
            store,
            hash,
            torrent,
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    fn library(&self, dir: &str) -> Result<LibraryFolders, String> {
        let engine = self.engine.lock().unwrap();
        // Tests that run beside this one hold the lock for moves, too.
        loop {
            match choose(&engine, &self.store, true, &text(&self.at(dir))) {
                Err(e) if e.starts_with("files are being moved") => std::thread::yield_now(),
                done => return done,
            }
        }
    }

    fn try_add(&self, dir: &Path) -> Result<(), String> {
        let options = AddOptions {
            layout: ContentLayout::Subfolder,
            ..Default::default()
        };
        let mut engine = self.engine.lock().unwrap();
        engine
            .add_with_options(self.hash.clone(), "Show".to_owned(), text(dir), options)
            .map_err(|e| e.to_string())
    }

    /// The torrent with its complete file in `save/Show`.
    fn add(&self) -> PathBuf {
        let file = self.at("save/Show").join(FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, vec![7; 20_000]).unwrap();
        self.try_add(&self.at("save")).unwrap();
        wait_until("checked", || {
            let mut engine = self.engine.lock().unwrap();
            engine.tick_elapsed(1);
            engine.jobs().iter().any(|j| j.state == JobState::Done)
        });
        file
    }

    /// Put an episode into the current library folder.
    fn use_library(&self) {
        let record = EpisodeRecord {
            series_title: "My Show".into(),
            episode_keys: vec!["S01E02".into()],
            job_id: self.hash.clone(),
            ..Default::default()
        };
        let add = |h: &mut EpisodeHistory| h.record_download(record);
        EpisodeHistory::transact_history(&self.store, add).unwrap();
        let done = Finished {
            id: &self.hash,
            name: "Show",
            dir: &self.at("save/Show"),
            torrent: Some(&self.torrent),
            selected: None,
        };
        let notes = add_finished(&self.store, &done);
        assert!(notes[0].starts_with("added 1 episode"), "{notes:?}");
    }

    fn remove(&self, delete: bool) -> Result<Option<String>, String> {
        let mut engine = self.engine.lock().unwrap();
        let removed = engine.remove(&self.hash, delete);
        removed.map_err(|e| e.to_string())
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn refused<T: std::fmt::Debug>(result: Result<T, String>, why: &str) {
    let e = result.unwrap_err();
    assert!(e.contains(why), "{e}");
}

const OWN: &str = "the library needs a folder of its own";
const LIBRARY: &str = "a library folder";

#[test]
fn a_library_may_not_share_with_the_download_folder() {
    let world = World::new();
    std::fs::create_dir_all(world.at("save/lib")).unwrap();
    link_dir(&world.at("save/lib"), &world.at("link"));
    for dir in ["save", "save/lib", "", "link", "other/../save"] {
        refused(world.library(dir), OWN);
    }
    refused(world.library("nowhere"), "not found");
    assert!(!world.library("library").unwrap().used);
}

#[test]
fn a_library_may_not_share_with_a_move_folder_or_a_torrent() {
    let world = World::new();
    world.try_add(&world.at("other")).unwrap();
    refused(world.library("other"), OWN);

    let world = World::new();
    let auto = pixeltorrent::automation::Automation {
        move_dir: text(&world.at("other")),
        ..Default::default()
    };
    world.store.save_automation(&auto).unwrap();
    refused(world.library("other"), OWN);
}

#[test]
fn a_former_torrent_folder_counts_while_it_is_there() {
    let world = World::new();
    let record = EpisodeRecord {
        series_id: "s".into(),
        episode_keys: vec!["S01E01".into()],
        job_id: "bb".into(),
        location: Some(text(&world.at("other/Show"))),
        ..Default::default()
    };
    let add = |h: &mut EpisodeHistory| h.record_download(record);
    EpisodeHistory::transact_history(&world.store, add).unwrap();
    std::fs::create_dir_all(world.at("other/Show")).unwrap();
    refused(world.library("other"), OWN);
    std::fs::remove_dir(world.at("other/Show")).unwrap();
    world.library("other").unwrap();
}

#[test]
fn torrents_are_not_added_to_a_library_folder() {
    let world = World::new();
    world.library("library").unwrap();
    std::fs::create_dir_all(world.at("library/sub")).unwrap();
    link_dir(&world.at("library/sub"), &world.at("link"));
    for dir in ["library", "library/sub", "library/new", "", "link"] {
        refused(world.try_add(&world.at(dir)), LIBRARY);
    }
    let settings = Settings {
        save_path: text(&world.at("library")),
        ..world.store.load_settings().unwrap()
    };
    let e = save_settings(&world.store, &settings).unwrap_err();
    assert!(e.message.contains(LIBRARY), "{}", e.message);
    assert_eq!(
        world.store.load_settings().unwrap().save_path,
        text(&world.at("save"))
    );
    world.try_add(&world.at("save")).unwrap();
}

#[test]
fn a_content_folder_that_links_into_the_library_is_not_opened() {
    let world = World::new();
    world.library("library").unwrap();
    link_dir(&world.at("library"), &world.at("save/Show"));
    world.try_add(&world.at("save")).unwrap();
    let jobs = world.engine.lock().unwrap().jobs();
    assert_eq!(jobs[0].state, JobState::Error);
    assert!(jobs[0].error.as_ref().unwrap().contains(LIBRARY));
    assert_eq!(std::fs::read_dir(world.at("library")).unwrap().count(), 0);
}

#[test]
fn a_torrent_is_not_moved_or_pointed_at_a_library_folder() {
    let world = World::new();
    let file = world.add();
    world.library("library").unwrap();
    let copy = world.at("library/Show").join(FILE);
    for mode in [LocationMode::Move, LocationMode::AlreadyThere] {
        let dir = text(&world.at("library"));
        let e = set_location(&world.engine, &world.store, &world.hash, &dir, mode).unwrap_err();
        assert!(e.message.contains(LIBRARY), "{}", e.message);
        assert!(file.is_file());
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(&file, &copy).unwrap();
    }
}

#[test]
fn locate_does_not_use_a_library_folder() {
    let world = World::new();
    let file = world.add();
    world.library("library").unwrap();
    std::fs::create_dir_all(world.at("library/Show")).unwrap();
    std::fs::copy(&file, world.at("library/Show").join(FILE)).unwrap();
    world.remove(false).unwrap();
    let backend = world.engine.lock().unwrap().backend().clone();
    let store = Mutex::new(world.store.clone());
    let e = locate_removed(&world.engine, &backend, &store, &world.at("library")).unwrap_err();
    assert!(e.message.contains(LIBRARY), "{}", e.message);
    assert!(world.engine.lock().unwrap().jobs().is_empty());
}

#[test]
fn a_former_library_folder_stays_apart_until_it_is_empty() {
    let world = World::new();
    world.add();
    world.library("library").unwrap();
    world.use_library();
    // Nothing went into this one, so it is not remembered.
    let folders = world.library("other").unwrap();
    assert_eq!(folders.former.len(), 1);
    world.remove(false).unwrap();
    refused(world.try_add(&world.at("library")), "was a library folder");
    std::fs::remove_dir_all(world.at("library/My Show")).unwrap();
    std::fs::create_dir_all(world.at("new")).unwrap();
    let folders = world.library("new").unwrap();
    assert_eq!(folders.former.len(), 1);
    world.try_add(&world.at("library")).unwrap();
    // Free for good: files of a torrent do not make it a library again.
    let folders = LibraryFolders::load(&world.store).unwrap();
    assert!(folders.former.is_empty());
}

#[test]
fn deleting_a_torrent_keeps_the_episode_in_the_library() {
    let world = World::new();
    let file = world.add();
    world.library("library").unwrap();
    world.use_library();
    assert_eq!(world.remove(true).unwrap(), None);
    assert!(!file.exists());
    let episode = world.at("library/My Show/Season 01/My Show - S01E02.mkv");
    assert_eq!(std::fs::read(episode).unwrap(), vec![7; 20_000]);
}

#[test]
fn a_delete_is_refused_when_the_list_cannot_be_read() {
    let world = World::new();
    let file = world.add();
    world.library("library").unwrap();
    let list = world.at("store/library_folders.json");
    std::fs::write(&list, b"{").unwrap();
    refused(world.remove(true), "nothing was deleted");
    assert!(file.is_file());
    assert_eq!(world.engine.lock().unwrap().jobs().len(), 1);
    // Saving the folder again repairs it; the damaged list is kept.
    world.library("library").unwrap();
    assert!(world.at("store/library_folders.json.damaged").is_file());
    assert_eq!(world.remove(true).unwrap(), None);
    assert!(!file.exists());
}

/// What the rules prevent, but an edited or restored file can bring about.
fn force_library(world: &World, dir: &Path) {
    world.library("library").unwrap();
    let list = world.at("store/library_folders.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    json["current"]["path"] = text(dir).into();
    json["current"]["real"] = text(dir).into();
    std::fs::write(&list, json.to_string()).unwrap();
}

#[test]
fn a_delete_never_reaches_into_a_library_folder() {
    let world = World::new();
    let file = world.add();
    force_library(&world, &world.at("save/Show"));
    refused(world.remove(true), "is not apart");
    assert!(file.is_file());

    // By another name of the folder: the delete itself finds out.
    let world = World::new();
    let file = world.add();
    link_dir(&world.at("save/Show"), &world.at("link"));
    force_library(&world, &world.at("link"));
    let note = world.remove(true).unwrap().unwrap();
    assert!(note.contains("in a library folder"), "{note}");
    assert!(file.is_file());
}

#[test]
fn a_drive_that_does_not_answer_is_not_waited_for() {
    let world = World::new();
    world.library("library").unwrap();
    let silent = world.at("other");
    silence_drive_for_test(silent.clone());
    refused(
        refuse(&world.store, std::slice::from_ref(&silent), &[]),
        "does not answer",
    );
    wake_drive_for_test(&silent);
    refuse(&world.store, &[silent], &[]).unwrap();
}
