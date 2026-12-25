//! Finished episodes in the library: names, links, copies, and what is left alone.

use pixeltorrent::commands::episode_history_rows_from;
use pixeltorrent::engine::{Engine, EngineCaps};
use pixeltorrent::history::{EpisodeHistory, EpisodeRecord};
use pixeltorrent::library_folders::{choose, set_copy, LibraryFolders};
use pixeltorrent::organize::{add_finished, Finished};
use pixeltorrent::peersession::{PeerSession, SessionConfig};
use pixeltorrent::store::{EpisodeHistoryEntry, Settings, Store};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "common/disk.rs"]
mod disk;
use disk::{link_dir, torrent_in_order};
#[path = "common/temp.rs"]
mod temp;

static NEXT: AtomicU64 = AtomicU64::new(0);

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

/// Every file below `root`, with `/`.
fn tree(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                found.push(name.replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

struct World {
    base: PathBuf,
    store: Store,
}

impl World {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-organize-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        temp::prepare(&base);
        std::fs::create_dir_all(base.join("library")).unwrap();
        let store = Store::open(base.join("store")).unwrap();
        let settings = Settings {
            save_path: base.join("save").to_string_lossy().into_owned(),
            ..Default::default()
        };
        store.save_settings(&settings).unwrap();
        let world = Self { base, store };
        world.turn(true).unwrap();
        world
    }

    fn turn(&self, on: bool) -> Result<LibraryFolders, String> {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        let engine = Engine::new(backend, self.store.clone(), caps);
        let library = self.library();
        // Tests that run beside this one hold the lock for moves, too.
        loop {
            match choose(&engine, &self.store, on, &library.to_string_lossy()) {
                Err(e) if e.starts_with("files are being moved") => std::thread::yield_now(),
                done => return done,
            }
        }
    }

    fn library(&self) -> PathBuf {
        self.base.join("library")
    }

    fn show(&self) -> PathBuf {
        self.base.join("save/Show")
    }

    fn record(&self, keys: &[&str]) {
        let record = EpisodeRecord {
            series_id: "s".into(),
            series_title: "My Show".into(),
            episode_keys: keys.iter().map(|k| (*k).to_owned()).collect(),
            job_id: "aa".into(),
            release_title: "[Group] My Show [1080p]".into(),
            completed_at: Some(1),
            ..Default::default()
        };
        let add = |h: &mut EpisodeHistory| h.record_download(record);
        assert!(EpisodeHistory::transact_history(&self.store, add).unwrap());
    }

    /// Put the files on disk and finish a torrent of them.
    fn finish(&self, files: &[(&str, &[u8])], only: Option<&[usize]>) -> Vec<String> {
        for (name, data) in files {
            write(&self.show().join(name), data);
        }
        self.finished(files, only)
    }

    fn finished(&self, files: &[(&str, &[u8])], only: Option<&[usize]>) -> Vec<String> {
        let list: Vec<(&str, Vec<u8>)> = files.iter().map(|(n, d)| (*n, d.to_vec())).collect();
        let (torrent, _) = torrent_in_order(&list, None);
        self.finished_torrent(&torrent, only)
    }

    fn finished_torrent(&self, torrent: &[u8], only: Option<&[usize]>) -> Vec<String> {
        let only: Option<HashSet<usize>> = only.map(|o| o.iter().copied().collect());
        let done = Finished {
            id: "aa",
            name: "Show",
            dir: &self.show(),
            torrent: Some(torrent),
            selected: only.as_ref(),
        };
        add_finished(&self.store, &done)
    }
}

const EPISODE: &str = "My Show/Season 01/My Show - S01E02.mkv";

#[test]
fn an_episode_gets_its_place_and_the_torrent_keeps_its_file() {
    let world = World::new();
    world.record(&["S01E02"]);
    // The only file for the only episode needs no telling name.
    let files: &[(&str, &[u8])] = &[("video.mkv", b"episode"), ("info.txt", b"text")];
    let notes = world.finish(files, None);
    assert_eq!(notes, ["added 1 episode of Show to the library"]);
    assert_eq!(tree(&world.library()), [EPISODE]);
    assert_eq!(
        std::fs::read(world.library().join(EPISODE)).unwrap(),
        b"episode"
    );
    assert_eq!(tree(&world.show()), ["info.txt", "video.mkv"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let inode = |p: PathBuf| std::fs::metadata(p).unwrap().ino();
        assert_eq!(
            inode(world.library().join(EPISODE)),
            inode(world.show().join("video.mkv")),
            "no space used twice"
        );
    }
    // A completion that comes again after a crash changes nothing.
    assert!(world.finished(files, None).is_empty());
    assert_eq!(tree(&world.library()), [EPISODE]);
    // The torrent's file going away leaves the library alone.
    std::fs::remove_dir_all(world.show()).unwrap();
    assert_eq!(
        std::fs::read(world.library().join(EPISODE)).unwrap(),
        b"episode"
    );
}

#[test]
fn a_batch_is_sorted_by_name_and_what_is_not_sure_stays_out() {
    let world = World::new();
    world.record(&["S02PACK", "E07"]);
    let notes = world.finish(
        &[
            ("My.Show.S02E01.1080p.mkv", b"one"),
            ("My.Show.S02E02.1080p.mkv", b"two"),
            ("[Group] My Show - 07 [1080p].mkv", b"seven"),
            ("Extras/My.Show.S02E03.mkv", b"extra"),
            ("My.Show.S02E01.sample.mkv", b"sample"),
            ("Other.Show.S02E04.1080p.mkv", b"other show"),
            ("My.Show.S03E01.1080p.mkv", b"other season"),
            ("My.Show.S02E05.1080p.mkv", b"not ticked"),
        ],
        Some(&[0, 1, 2, 3, 4, 5, 6]),
    );
    assert_eq!(
        tree(&world.library()),
        [
            "My Show/My Show - 07.mkv",
            "My Show/Season 02/My Show - S02E01.mkv",
            "My Show/Season 02/My Show - S02E02.mkv",
        ]
    );
    assert_eq!(
        notes,
        [
            "added 3 episodes of Show to the library",
            "2 video files of Show not added to the library: not sure which episode",
        ]
    );
}

#[test]
fn a_file_in_the_library_is_never_replaced() {
    let world = World::new();
    world.record(&["S01E02"]);
    write(&world.library().join(EPISODE), b"theirs!");
    world.finish(&[("video.mkv", b"episode")], None);
    assert_eq!(
        std::fs::read(world.library().join(EPISODE)).unwrap(),
        b"theirs!"
    );
    let second = "My Show/Season 01/My Show - S01E02 (2).mkv";
    assert_eq!(
        std::fs::read(world.library().join(second)).unwrap(),
        b"episode"
    );
    world.finished(&[("video.mkv", b"episode")], None);
    assert_eq!(tree(&world.library()).len(), 2, "not a third time");
}

#[test]
fn nothing_happens_when_it_is_off_or_the_show_is_not_followed() {
    let world = World::new();
    let files: &[(&str, &[u8])] = &[("My.Show.S01E02.mkv", b"episode")];
    assert!(world.finish(files, None).is_empty());
    assert!(tree(&world.library()).is_empty());
    world.record(&["S01E02"]);
    world.turn(false).unwrap();
    assert!(world.finish(files, None).is_empty());
    assert!(tree(&world.library()).is_empty());
}

#[test]
fn a_missing_library_or_an_unfinished_file_is_told() {
    let world = World::new();
    world.record(&["S01E02"]);
    write(&world.show().join("video.mkv"), b"epis");
    let notes = world.finished(&[("video.mkv", b"episode")], None);
    assert!(notes[0].contains("not whole"), "{notes:?}");
    std::fs::remove_dir(world.library()).unwrap();
    let notes = world.finish(&[("video.mkv", b"episode")], None);
    assert!(notes[0].contains("is not there"), "{notes:?}");
    assert!(
        !world.library().exists(),
        "a drive that is away is not faked"
    );
}

#[test]
fn a_link_in_the_library_is_not_followed_out() {
    let world = World::new();
    world.record(&["S01E02"]);
    let outside = world.base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    link_dir(&outside, &world.library().join("My Show"));
    let notes = world.finish(&[("video.mkv", b"episode")], None);
    assert!(notes[0].contains("leads out"), "{notes:?}");
    assert!(tree(&outside).is_empty());
}

/// Two episodes and a text file, each on whole pieces of 16 KiB. The hashes
/// are not real: the library goes by names and lengths.
fn v2_torrent(files: &[(&str, usize)], hybrid: bool) -> Vec<u8> {
    let mut info = b"d9:file treed".to_vec();
    for (i, (name, len)) in files.iter().enumerate() {
        info.extend(format!("{}:{name}d0:d6:lengthi{len}e11:pieces root32:", name.len()).bytes());
        info.extend([i as u8 + 1; 32]);
        info.extend(b"ee");
    }
    info.push(b'e');
    let mut pieces = 0;
    if hybrid {
        info.extend(b"5:filesl");
        for (i, (name, len)) in files.iter().enumerate() {
            info.extend(format!("d6:lengthi{len}e4:pathl{}:{name}ee", name.len()).bytes());
            pieces += 1;
            if i + 1 < files.len() {
                let pad = 16384 - len;
                info.extend(b"d4:attr1:p");
                let at = pad.to_string();
                info.extend(format!("6:lengthi{pad}e4:pathl4:.pad{}:{at}ee", at.len()).bytes());
            }
        }
        info.push(b'e');
    }
    info.extend(b"12:meta versioni2e4:name4:Show12:piece lengthi16384e");
    if hybrid {
        info.extend(format!("6:pieces{}:", pieces * 20).bytes());
        info.extend(vec![7; pieces * 20]);
    }
    info.push(b'e');
    let mut torrent = b"d4:info".to_vec();
    torrent.extend(info);
    torrent.extend(b"12:piece layersdee");
    torrent
}

#[test]
fn v2_and_hybrid_torrents_are_added_too() {
    let files: &[(&str, &[u8])] = &[
        ("My.Show.S01E01.mkv", b"first"),
        ("My.Show.S01E02.mkv", b"the second"),
        ("notes.txt", b"text"),
        ("z.My.Show.S01E03.mkv", b"not ticked"),
    ];
    let lens: Vec<(&str, usize)> = files.iter().map(|(n, d)| (*n, d.len())).collect();
    for hybrid in [false, true] {
        let world = World::new();
        world.record(&["S01PACK"]);
        for (name, data) in files {
            write(&world.show().join(name), data);
        }
        let torrent = v2_torrent(&lens, hybrid);
        // Padding files count in the numbers of a hybrid torrent.
        let listed = pixeltorrent::peersession::list_files_from_bytes(&torrent).unwrap();
        assert_eq!(listed.len(), if hybrid { 7 } else { 4 });
        let ticked = listed.iter().filter(|f| !f.path.starts_with("z."));
        let ticked: Vec<usize> = ticked.map(|f| f.index).collect();
        let notes = world.finished_torrent(&torrent, Some(&ticked));
        assert_eq!(notes, ["added 2 episodes of Show to the library"]);
        let first = "My Show/Season 01/My Show - S01E01.mkv";
        assert_eq!(tree(&world.library()), [first, EPISODE]);
        let read = |place: &str| std::fs::read(world.library().join(place)).unwrap();
        assert_eq!(read(first), b"first");
        assert_eq!(read(EPISODE), b"the second");
    }
}

#[test]
fn a_file_with_two_episodes_is_named_for_both() {
    let world = World::new();
    world.record(&["S01E01", "S01E02", "S01E03", "E07", "E08"]);
    let notes = world.finish(
        &[
            ("My.Show.S01E01-E02.1080p.mkv", b"double"),
            ("My.Show.S01E03.1080p.mkv", b"three"),
            // One of the two is not recorded.
            ("My.Show.S01E03E04.1080p.mkv", b"not ours"),
        ],
        None,
    );
    assert_eq!(
        tree(&world.library()),
        [
            "My Show/Season 01/My Show - S01E01-E02.mkv",
            "My Show/Season 01/My Show - S01E03.mkv",
        ]
    );
    assert_eq!(notes.len(), 2, "{notes:?}");
}

#[test]
fn with_copy_ticked_the_library_has_a_file_of_its_own() {
    let world = World::new();
    set_copy(&world.store, true).unwrap();
    world.record(&["S01E02"]);
    let files: &[(&str, &[u8])] = &[("video.mkv", b"episode")];
    world.finish(files, None);
    assert_eq!(tree(&world.library()), [EPISODE]);
    // Writing to the torrent's file does not reach it.
    std::fs::write(world.show().join("video.mkv"), b"changed").unwrap();
    assert_eq!(
        std::fs::read(world.library().join(EPISODE)).unwrap(),
        b"episode"
    );
}

#[test]
fn the_history_says_where_in_the_library_an_episode_is() {
    let world = World::new();
    world.record(&["S01E02"]);
    let files: &[(&str, &[u8])] = &[("video.mkv", b"episode")];
    world.finish(files, None);
    // A completion that comes again notes it once.
    world.finished(files, None);
    let history = world.store.episode_history_load().entry;
    let EpisodeHistoryEntry::Loaded(history) = history else {
        panic!("no history");
    };
    let there = world.library().join(EPISODE);
    let noted = &history.records[0].library_files;
    assert_eq!(noted.len(), 1);
    // Compared as paths: Windows writes the separators the other way.
    assert_eq!(Path::new(&noted[0]), there);
    let rows = episode_history_rows_from(&history.records);
    assert!(rows[0].library_label.starts_with("In the library: "));
    std::fs::remove_file(there).unwrap();
    let rows = episode_history_rows_from(&history.records);
    assert_eq!(rows[0].library_open, "");
}
