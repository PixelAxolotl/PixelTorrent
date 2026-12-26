//! A file of a torrent that has another name elsewhere (an episode in the
//! library): opening, repairing and downloading never change that other name.

use pixeltorrent::commands;
use pixeltorrent::engine::{AddSpec, Backend, Engine, EngineCaps, JobState};
use pixeltorrent::guarded_storage::{file_id, folder_id, links, Expect};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::store::Store;
use std::fs::File;
use std::path::{Path, PathBuf};

#[path = "common/disk.rs"]
mod disk;
use disk::{serve, torrent_in_order, wait_until};
#[path = "common/temp.rs"]
mod temp;

const LEN: usize = 100_000;

fn bytes(seed: u8, len: usize) -> Vec<u8> {
    let byte = |i: usize| (i % 251) as u8 ^ seed ^ (i >> 9) as u8;
    (0..len).map(byte).collect()
}

struct World {
    base: PathBuf,
    /// The name the torrent uses.
    own: PathBuf,
    /// The other name of the same file.
    library: PathBuf,
    torrent: Vec<u8>,
    hash: String,
}

/// `there` is on disk under both names; the torrent and its web seed have
/// `wanted`.
fn world(tag: &str, there: &[u8], wanted: &[u8]) -> World {
    let base = std::env::temp_dir().join(format!("pt-shared-{tag}-{}", std::process::id()));
    temp::prepare(&base);
    let (host, show) = (base.join("host/Show"), base.join("save/Show"));
    let library = base.join("library/episode.mkv");
    for dir in [&host, &show, &base.join("library")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(host.join("a.mkv"), wanted).unwrap();
    let own = show.join("a.mkv");
    std::fs::write(&own, there).unwrap();
    std::fs::hard_link(&own, &library).unwrap();
    let seed = format!("http://127.0.0.1:{}/", serve(base.join("host")));
    let files = [("a.mkv", wanted.to_vec())];
    let (torrent, hash) = torrent_in_order(&files, Some(&seed));
    World {
        base,
        own,
        library,
        torrent,
        hash,
    }
}

impl World {
    fn session(&self) -> PeerSession {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let session = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        let bytes = self.torrent.clone();
        session.remember_source(&self.hash, Source::TorrentBytes { bytes });
        session
    }

    /// Open the torrent over what is there and wait until it is whole.
    fn download(&self) {
        let mut session = self.session();
        let spec = AddSpec {
            output_dir: self.base.join("save").to_string_lossy().into_owned(),
            folder: "Show".into(),
            only_files: None,
            file_priorities: None,
            sequential: None,
        };
        session.configure_add(&self.hash, &spec);
        let handle = session.add_torrent(&self.hash).unwrap().unwrap();
        wait_until("the download", || handle.stats().finished);
    }

    fn no_staging_left(&self) {
        let names = std::fs::read_dir(self.own.parent().unwrap()).unwrap();
        assert_eq!(names.count(), 1);
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

fn same_file(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| file_id(&File::open(p).unwrap()).unwrap();
    id(a).is_some() && id(a) == id(b)
}

#[test]
fn another_torrent_at_the_same_place_does_not_change_the_other_name() {
    // The same length, and one that has to be cut or made longer.
    for (tag, len) in [("same", LEN), ("longer", LEN + 50_000), ("shorter", 50_000)] {
        let (episode, other) = (bytes(1, len), bytes(2, LEN));
        let world = world(tag, &episode, &other);
        world.download();
        assert!(read(&world.library) == episode, "{tag}: the library file");
        assert!(read(&world.own) == other, "{tag}: the torrent's file");
        world.no_staging_left();
    }
}

#[test]
fn a_whole_file_is_seeded_without_a_copy() {
    let episode = bytes(1, LEN);
    let world = world("whole", &episode, &episode);
    world.download();
    assert!(same_file(&world.own, &world.library));
    assert_eq!(links(&File::open(&world.own).unwrap()).unwrap(), 2);
}

#[test]
fn a_repair_leaves_the_other_name_as_it_is() {
    let episode = bytes(1, LEN);
    let world = world("repair", &episode, &episode);
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let store = Store::open(world.base.join("store")).unwrap();
    let mut engine = Engine::new(world.session(), store, caps);
    let save = world.base.join("save").to_string_lossy().into_owned();
    let (id, folder) = (world.hash.clone(), Some("Show".into()));
    engine
        .add_import(id.clone(), "Show".into(), save, folder, true, false)
        .unwrap();
    let mut whole = |what: &str| {
        wait_until(what, || {
            engine.tick_elapsed(1);
            let job = &engine.jobs()[0];
            job.downloaded_bytes == LEN as u64 && job.state != JobState::Queued
        })
    };
    whole("the first check");
    assert!(same_file(&world.own, &world.library));

    // Somebody edits the episode in the library, which is the same file.
    let mut edited = episode.clone();
    edited[40_000] ^= 0xff;
    std::fs::write(&world.library, &edited).unwrap();
    assert!(commands::recheck_job(&mut engine, &id).unwrap().repaired);
    wait_until("the repair", || {
        engine.tick_elapsed(1);
        read(&world.own) == episode
    });
    assert!(read(&world.library) == edited);
    world.no_staging_left();
}

#[test]
fn a_guarded_open_does_not_write_through_either() {
    let (episode, other) = (bytes(1, LEN), bytes(2, LEN));
    let world = world("guarded", &episode, &other);
    let root = world.own.parent().unwrap();
    let file = File::open(&world.own).unwrap();
    let meta = file.metadata().unwrap();
    let plan = vec![Expect::Writable {
        len: meta.len(),
        mtime: meta.modified().unwrap(),
        id: file_id(&file).unwrap(),
    }];
    let mut session = world.session();
    let handle = session
        .add_guarded(&world.hash, root, folder_id(root).unwrap(), plan)
        .unwrap();
    wait_until("the check", || handle.as_ref().unwrap().is_paused());
    session.resume_torrent(&handle).unwrap();
    let stats = || handle.as_ref().unwrap().stats();
    wait_until("the download", || stats().finished);
    assert!(read(&world.library) == episode);
    assert!(read(&world.own) == other);
    // It is still known as the torrent's own file.
    let marks = session.file_marks(&world.hash).unwrap();
    let saved = serde_json::to_value(marks).unwrap();
    assert!(!saved["files"]["0"].is_null(), "{saved}");
}
