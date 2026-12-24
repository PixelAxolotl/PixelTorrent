//! Removing with data deletes the torrent's own files and nothing else, with a
//! real librqbit session and real folders.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use pixeltorrent::commands::{remove_jobs_with_history, set_location, LocationMode};
use pixeltorrent::engine::{AddOptions, Engine, EngineCaps, JobState};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::store::{ContentLayout, Store};

#[path = "common/disk.rs"]
mod disk;
use disk::{link_dir, torrent_in_order, wait_until};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed ^ (i >> 9) as u8)
        .collect()
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

struct World {
    base: PathBuf,
    engine: Engine<PeerSession>,
    store: Store,
}

impl World {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-remove-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("save")).unwrap();
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(base.join("default"), config).unwrap();
        let store = Store::open(base.join("store")).unwrap();
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        let engine = Engine::new(backend, store.clone(), caps);
        Self {
            base,
            engine,
            store,
        }
    }

    fn save(&self) -> PathBuf {
        self.base.join("save")
    }

    fn show(&self) -> PathBuf {
        self.save().join("Show")
    }

    /// Put `files` in `save/Show` and add their torrent over them.
    fn add(&mut self, files: &[(&str, Vec<u8>)], only: Option<&[usize]>) -> String {
        for (name, data) in files {
            write(&self.show().join(name), data);
        }
        let (torrent, hash) = torrent_in_order(files, None);
        self.engine
            .backend()
            .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
        let save = self.save().to_string_lossy().into_owned();
        let options = AddOptions {
            only_files: only.map(|o| o.iter().copied().collect::<HashSet<_>>()),
            layout: ContentLayout::Subfolder,
            ..Default::default()
        };
        self.engine
            .add_with_options(hash.clone(), "Show".to_owned(), save, options)
            .unwrap();
        let engine = &mut self.engine;
        wait_until("checked", || {
            engine.tick_elapsed(1);
            engine
                .jobs()
                .iter()
                .any(|j| j.id == hash && j.state == JobState::Done)
        });
        hash
    }

    fn gone(&self, hash: &str) -> bool {
        !self.engine.jobs().iter().any(|j| j.id == hash)
    }
}

fn two() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.bin", content(20_000, 1)),
        ("sub/deep/b.bin", content(20_000, 2)),
    ]
}

#[test]
fn files_that_are_not_the_torrents_survive() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    let show = world.show();
    write(&show.join("mine.txt"), b"keep me");
    write(&show.join("sub/mine.txt"), b"keep me too");
    std::fs::create_dir(show.join("empty")).unwrap();

    let note = world.engine.remove(&hash, true).unwrap().expect("a note");

    assert!(world.gone(&hash));
    assert!(note.contains("kept"), "{note}");
    assert!(note.contains(&*show.to_string_lossy()), "{note}");
    assert_eq!(std::fs::read(show.join("mine.txt")).unwrap(), b"keep me");
    assert_eq!(
        std::fs::read(show.join("sub/mine.txt")).unwrap(),
        b"keep me too"
    );
    assert!(show.join("empty").is_dir());
    assert!(!show.join("a.bin").exists());
    assert!(!show.join("sub").join("deep").exists());
}

#[test]
fn a_folder_with_only_the_torrent_in_it_disappears_with_unticked_files() {
    let mut world = World::new();
    let hash = world.add(&two(), Some(&[0]));
    assert!(world.show().join("sub/deep/b.bin").exists());

    assert_eq!(world.engine.remove(&hash, true).unwrap(), None);

    assert!(!world.show().exists());
    assert!(world.save().is_dir());
}

#[test]
fn a_file_that_is_already_gone_is_not_an_error() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    world.engine.pause(&hash).unwrap();
    std::fs::remove_file(world.show().join("a.bin")).unwrap();

    assert_eq!(world.engine.remove(&hash, true).unwrap(), None);
    assert!(!world.show().exists());
}

#[test]
fn a_file_that_cannot_be_deleted_is_counted_and_the_rest_still_go() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    let stuck = world.show().join("a.bin");
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared for reading and writing, not for deleting.
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&stuck)
            .unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(world.show(), std::fs::Permissions::from_mode(0o555)).unwrap();
    }

    let err = world.engine.remove(&hash, true).unwrap_err().to_string();

    #[cfg(windows)]
    drop(held);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(world.show(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(err.contains("could not delete 1 file"), "{err}");
    assert!(world.gone(&hash));
    assert!(stuck.exists());
    assert!(!world.show().join("sub/deep/b.bin").exists());
}

#[test]
fn a_file_another_job_also_claims_stays() {
    let mut world = World::new();
    let shared = ("a.bin", content(20_000, 1));
    let first = world.add(&[shared.clone(), ("b.bin", content(20_000, 2))], None);
    // Imported: the one way two jobs end up in the same folder.
    let theirs = [shared, ("c.bin", content(20_000, 3))];
    write(&world.show().join("c.bin"), &theirs[1].1);
    let (torrent, second) = torrent_in_order(&theirs, None);
    world
        .engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes: torrent });
    let save = world.save().to_string_lossy().into_owned();
    let folder = Some("Show".to_owned());
    world
        .engine
        .add_import(second.clone(), "Show".to_owned(), save, folder, true, false)
        .unwrap();
    assert_eq!(world.engine.content_dir(&second), world.show());

    world.engine.remove(&first, true).unwrap();

    assert!(world.show().join("a.bin").exists());
    assert!(!world.show().join("b.bin").exists());
    assert!(world.show().join("c.bin").exists());
    assert!(!world.gone(&second));
}

#[test]
fn an_unknown_file_list_deletes_nothing() {
    let mut world = World::new();
    let save = world.save().to_string_lossy().into_owned();
    // A magnet that never got its metadata.
    let id = "0123456789abcdef0123456789abcdef01234567";
    world.engine.backend().remember_source(
        id,
        Source::Magnet {
            link: format!("magnet:?xt=urn:btih:{id}"),
        },
    );
    let paused = AddOptions {
        paused: true,
        layout: ContentLayout::Subfolder,
        ..Default::default()
    };
    world
        .engine
        .add_with_options(id.to_owned(), "Show".to_owned(), save, paused)
        .unwrap();
    write(&world.show().join("mine.txt"), b"keep me");

    let note = world.engine.remove(id, true).unwrap().expect("a note");

    assert!(world.gone(id));
    assert!(note.contains("left"), "{note}");
    assert!(world.show().join("mine.txt").exists());
}

#[test]
fn a_linked_folder_is_never_followed_out() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    world.engine.pause(&hash).unwrap();
    let outside = world.base.join("outside");
    write(&outside.join("b.bin"), b"not yours");
    std::fs::remove_dir_all(world.show().join("sub").join("deep")).unwrap();
    link_dir(&outside, &world.show().join("sub").join("deep"));

    let err = world.engine.remove(&hash, true).unwrap_err().to_string();

    assert!(err.contains("outside"), "{err}");
    assert!(world.gone(&hash));
    assert_eq!(std::fs::read(outside.join("b.bin")).unwrap(), b"not yours");
    assert!(!world.show().join("a.bin").exists());
}

#[cfg(unix)]
#[test]
fn a_linked_file_is_never_followed_out() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    world.engine.pause(&hash).unwrap();
    let outside = world.base.join("outside.bin");
    write(&outside, b"not yours");
    std::fs::remove_file(world.show().join("a.bin")).unwrap();
    std::os::unix::fs::symlink(&outside, world.show().join("a.bin")).unwrap();

    assert!(world.engine.remove(&hash, true).is_err());
    assert_eq!(std::fs::read(outside).unwrap(), b"not yours");
}

#[test]
fn the_list_and_the_seed_goal_keep_other_files() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    write(&world.show().join("mine.txt"), b"keep me");
    let report = remove_jobs_with_history(
        &mut world.engine,
        &world.store,
        std::slice::from_ref(&hash),
        true,
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.notices[0].contains("kept"), "{:?}", report.notices);
    assert!(world.show().join("mine.txt").exists());
    assert!(!world.show().join("a.bin").exists());

    // A seed goal removes the job and never its data.
    let hash = world.add(&two(), None);
    world.engine.set_seeding(0.0, 1, true);
    let engine = &mut world.engine;
    wait_until("the seed goal removes the job", || {
        engine.tick_elapsed(1);
        engine.take_completions();
        engine.jobs().is_empty()
    });
    assert!(world.gone(&hash));
    assert!(world.show().join("mine.txt").exists());
    assert!(world.show().join("a.bin").exists());
}

#[test]
fn a_content_folder_swapped_for_a_link_out_is_left_alone() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    let outside = world.base.join("outside");
    for (name, _) in two() {
        write(&outside.join(name), b"not yours");
    }
    std::fs::remove_dir_all(world.show()).unwrap();
    link_dir(&outside, &world.show());

    let note = world.engine.remove(&hash, true).unwrap().expect("a note");

    assert!(note.contains("left in place"), "{note}");
    for (name, _) in two() {
        assert_eq!(std::fs::read(outside.join(name)).unwrap(), b"not yours");
    }
}

#[test]
fn a_flat_torrent_leaves_the_name_of_an_unticked_file_alone() {
    let mut world = World::new();
    // Whole pieces each, so the ticked file verifies without the other one.
    let files = [("a.bin", content(16_384, 1)), ("b.bin", content(16_384, 2))];
    write(&world.save().join(files[0].0), &files[0].1);
    let (torrent, hash) = torrent_in_order(&files, None);
    world
        .engine
        .backend()
        .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
    let save = world.save().to_string_lossy().into_owned();
    let options = AddOptions {
        only_files: Some([0].into()),
        layout: ContentLayout::NoSubfolder,
        ..Default::default()
    };
    world
        .engine
        .add_with_options(hash.clone(), "Show".to_owned(), save, options)
        .unwrap();
    let engine = &mut world.engine;
    wait_until("checked", || {
        engine.tick_elapsed(1);
        engine.jobs()[0].state == JobState::Done
    });
    // A file of the user's that happens to have the unticked file's name.
    let theirs = world.save().join(files[1].0);
    write(&theirs, b"not the torrent's");

    world.engine.remove(&hash, true).unwrap();

    assert!(world.gone(&hash));
    assert!(!world.save().join(files[0].0).exists());
    assert_eq!(std::fs::read(theirs).unwrap(), b"not the torrent's");
}

#[test]
fn a_link_inside_the_folder_is_never_deleted_through() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    world.engine.pause(&hash).unwrap();
    let show = world.show();
    // The user replaced a folder of the torrent with a link to their own.
    let mine = show.join("mine");
    write(&mine.join("b.bin"), b"keep me");
    std::fs::remove_dir_all(show.join("sub").join("deep")).unwrap();
    link_dir(&mine, &show.join("sub").join("deep"));

    let note = world.engine.remove(&hash, true).unwrap().expect("a note");

    assert!(note.contains("kept"), "{note}");
    assert_eq!(std::fs::read(mine.join("b.bin")).unwrap(), b"keep me");
    assert!(std::fs::symlink_metadata(show.join("sub").join("deep")).is_ok());
    assert!(!show.join("a.bin").exists());
}

#[test]
fn a_content_folder_linked_to_a_neighbour_is_left_alone() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    world.engine.pause(&hash).unwrap();
    let theirs = world.save().join("Theirs");
    for (name, _) in two() {
        write(&theirs.join(name), b"not yours");
    }
    std::fs::remove_dir_all(world.show()).unwrap();
    link_dir(&theirs, &world.show());

    let note = world.engine.remove(&hash, true).unwrap().expect("a note");

    assert!(note.contains("left in place"), "{note}");
    for (name, _) in two() {
        assert_eq!(std::fs::read(theirs.join(name)).unwrap(), b"not yours");
    }
}

/// A one-piece torrent "Show": `a.bin`, then a padding entry `.pad/100`.
fn padded(data: &[u8]) -> (Vec<u8>, String) {
    let mut all = data.to_vec();
    all.extend([0u8; 100]);
    let mut out = format!(
        "d4:infod5:filesld6:lengthi{}e4:pathl5:a.bineed4:attr1:p6:lengthi100e4:pathl4:.pad3:100eee\
         4:name4:Show12:piece lengthi16384e6:pieces20:",
        data.len()
    )
    .into_bytes();
    out.extend(pixeltorrent::verification::sha1(&all));
    out.extend(b"ee");
    let hash = librqbit::torrent_from_bytes(&out)
        .unwrap()
        .info_hash
        .as_string();
    (out, hash)
}

#[test]
fn a_padding_entry_is_not_a_file_to_delete() {
    let mut world = World::new();
    let data = content(1_000, 7);
    write(&world.show().join("a.bin"), &data);
    let (torrent, hash) = padded(&data);
    world
        .engine
        .backend()
        .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
    let save = world.save().to_string_lossy().into_owned();
    let options = AddOptions {
        layout: ContentLayout::Subfolder,
        ..Default::default()
    };
    world
        .engine
        .add_with_options(hash.clone(), "Show".to_owned(), save, options)
        .unwrap();
    let engine = &mut world.engine;
    wait_until("checked", || {
        engine.tick_elapsed(1);
        engine.jobs()[0].state == JobState::Done
    });
    // Padding is never written, so this is the user's.
    let mine = world.show().join(".pad/100");
    write(&mine, b"keep me");

    world.engine.remove(&hash, true).unwrap();

    assert!(!world.show().join("a.bin").exists());
    assert_eq!(std::fs::read(mine).unwrap(), b"keep me");
}

/// A magnet that never got its metadata, saving into `dir`.
fn add_unknown(world: &mut World, dir: &Path) {
    let id = "0123456789abcdef0123456789abcdef01234567";
    world.engine.backend().remember_source(
        id,
        Source::Magnet {
            link: format!("magnet:?xt=urn:btih:{id}"),
        },
    );
    let paused = AddOptions {
        paused: true,
        layout: ContentLayout::NoSubfolder,
        ..Default::default()
    };
    let dir = dir.to_string_lossy().into_owned();
    world
        .engine
        .add_with_options(id.to_owned(), "unknown".to_owned(), dir, paused)
        .unwrap();
}

#[test]
fn files_that_a_torrent_with_an_unknown_list_could_own_are_kept() {
    for overlapping in [true, false] {
        let mut world = World::new();
        let hash = world.add(&two(), None);
        let dir = if overlapping {
            world.save()
        } else {
            world.base.join("elsewhere")
        };
        add_unknown(&mut world, &dir);

        let note = world.engine.remove(&hash, true).unwrap();

        assert_eq!(world.show().join("a.bin").exists(), overlapping);
        if overlapping {
            let note = note.expect("a note");
            assert!(note.contains("kept"), "{note}");
        }
    }
}

#[cfg(windows)]
#[test]
fn a_file_another_job_claims_in_another_case_stays() {
    let mut world = World::new();
    let first = world.add(&[("a.bin", content(20_000, 1))], None);
    let theirs = [("A.BIN", content(20_000, 1))];
    let (torrent, second) = torrent_in_order(
        &[("A.BIN", theirs[0].1.clone()), ("c.bin", content(9, 3))],
        None,
    );
    world
        .engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes: torrent });
    let save = world.save().to_string_lossy().into_owned();
    let folder = Some("Show".to_owned());
    world
        .engine
        .add_import(second, "Show".to_owned(), save, folder, true, false)
        .unwrap();

    world.engine.remove(&first, true).unwrap();

    assert!(world.show().join("a.bin").exists());
}

/// A torrent with an unticked `b.bin`, relocated to where the user has a file
/// of that name.
#[test]
fn set_location_leaves_a_file_with_the_name_of_an_unticked_one_alone() {
    // b.bin starts on a piece of its own, then shares one with a.bin.
    for (len, theirs) in [(16_384, content(16_384, 9)), (20_000, b"short".to_vec())] {
        for mode in [LocationMode::Move, LocationMode::AlreadyThere] {
            let mut world = World::new();
            let files = [("a.bin", content(len, 1)), ("b.bin", content(16_384, 2))];
            let hash = world.add(&files, Some(&[0]));
            let size = world.engine.jobs()[0].size_bytes;
            let target = world.base.join("new");
            let mine = target.join("Show").join("b.bin");
            write(&mine, &theirs);
            if mode == LocationMode::AlreadyThere {
                write(&target.join("Show").join("a.bin"), &files[0].1);
            }
            let engine = Mutex::new(world.engine);
            let to = target.to_string_lossy().into_owned();
            let result = set_location(&engine, &world.store, &hash, &to, mode);
            let mut engine = engine.into_inner().unwrap();
            assert_eq!(result.is_ok(), len == 16_384, "{result:?}");
            wait_until("checked", || {
                engine.tick_elapsed(1);
                engine.jobs()[0].state == JobState::Done
            });
            assert_eq!(engine.jobs()[0].size_bytes, size);
            engine.save_all().unwrap();
            assert!(std::fs::read(&mine).unwrap() == theirs);
            if len == 16_384 {
                let note = engine.remove(&hash, true).unwrap().expect("a note");
                assert!(note.contains("kept"), "{note}");
                assert!(std::fs::read(&mine).unwrap() == theirs);
                assert!(!target.join("Show").join("a.bin").exists());
            }
        }
    }
}

/// The user's own files under the names of a torrent that was never opened.
#[test]
fn a_torrent_that_was_never_opened_deletes_nothing() {
    for layout in [ContentLayout::Subfolder, ContentLayout::NoSubfolder] {
        let mut world = World::new();
        let dir = match layout {
            ContentLayout::Subfolder => world.show(),
            _ => world.save(),
        };
        for (name, _) in two() {
            write(&dir.join(name), b"mine");
        }
        let (torrent, hash) = torrent_in_order(&two(), None);
        world
            .engine
            .backend()
            .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
        let options = AddOptions {
            paused: true,
            layout,
            ..Default::default()
        };
        let save = world.save().to_string_lossy().into_owned();
        world
            .engine
            .add_with_options(hash.clone(), "Show".to_owned(), save, options)
            .unwrap();

        let note = world.engine.remove(&hash, true).unwrap().expect("a note");

        assert!(note.contains("kept"), "{note}");
        for (name, _) in two() {
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"mine");
        }
    }
}

/// One downloaded file was replaced by the user while the app was closed.
#[test]
fn a_replacement_for_a_missing_file_is_not_deleted() {
    for checked in [true, false] {
        let mut world = World::new();
        let hash = world.add(&two(), None);
        world.engine.save_all().unwrap();
        let mine = world.show().join("a.bin");
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        world.engine = Engine::new(world.engine.backend().clone(), world.store.clone(), caps);
        std::fs::write(&mine, b"mine").unwrap();
        world.engine.load_resumes().unwrap();
        if checked {
            let engine = &mut world.engine;
            wait_until("the file check", || {
                engine.tick_elapsed(1);
                engine.jobs()[0].state == JobState::PartlyMissing
            });
        }

        let note = world.engine.remove(&hash, true).unwrap().expect("a note");

        assert!(note.contains("kept"), "{note}");
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
        assert!(!world.show().join("sub/deep/b.bin").exists());
    }
}

/// The torrent of `files` saved by an earlier run and not open now.
fn not_open(
    files: &[(&str, Vec<u8>)],
    only: Option<&[usize]>,
    saved: serde_json::Value,
) -> (World, String) {
    let mut world = World::new();
    let hash = world.add(files, only);
    world.engine.save_all().unwrap();
    let mut resume: serde_json::Value =
        serde_json::from_slice(&world.store.load_resume(&hash).unwrap()).unwrap();
    for (key, value) in saved.as_object().unwrap() {
        resume[key] = value.clone();
    }
    let bytes = serde_json::to_vec(&resume).unwrap();
    world.store.save_resume(&hash, &bytes).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let backend = world.engine.backend().clone();
    world.engine = Engine::new(backend, world.store.clone(), caps);
    // The queue opens nothing while the disk is full.
    world.engine.set_disk_block(Some("full".to_owned()));
    world.engine.load_resumes().unwrap();
    (world, hash)
}

#[test]
fn empty_files_of_a_torrent_that_is_not_open_are_deleted() {
    let files = [
        ("a.bin", content(20_000, 1)),
        ("placeholder.bin", content(20_000, 2)),
        ("empty.nfo", Vec::new()),
        ("unfinished.bin", content(20_000, 3)),
        ("mine.txt", content(20_000, 4)),
    ];
    let saved = serde_json::json!({
        "paused": true, "completed_at": null, "finished": false,
        "progress": [20_000, 0, 0, 0, 0],
    });
    let (mut world, hash) = not_open(&files, Some(&[0, 2, 3, 4]), saved);
    let at = |name: &str| world.base.join("save/Show").join(name);
    let (left, mine) = (at("unfinished.bin"), at("mine.txt"));
    let gone = [at("a.bin"), at("placeholder.bin"), at("empty.nfo")];
    write(&gone[1], b"");
    write(&left, &[0; 20_000]);
    write(&mine, b"mine");

    let note = world.engine.remove(&hash, true).unwrap().expect("a note");

    assert!(gone.iter().all(|path| !path.exists()));
    assert!(note.contains("unfinished files of this torrent"), "{note}");
    assert!(left.exists());
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
}

/// Saved by a version that did not keep progress.
#[test]
fn a_finished_torrent_from_an_older_version_deletes_its_files() {
    let files = [
        ("a.bin", content(20_000, 1)),
        ("unticked.bin", content(20_000, 2)),
        ("replaced.bin", content(20_000, 3)),
    ];
    for finished in [true, false] {
        let done = finished.then_some(1);
        let saved = serde_json::json!({
            "paused": false, "completed_at": done, "finished": null, "progress": [],
        });
        let (mut world, hash) = not_open(&files, Some(&[0, 2]), saved);
        let show = world.show();
        write(&show.join("unticked.bin"), &files[1].1);
        write(&show.join("replaced.bin"), b"mine");

        let note = world.engine.remove(&hash, true).unwrap().expect("a note");

        assert_eq!(show.join("a.bin").exists(), !finished);
        assert!(note.contains("nothing was saved"), "{note}");
        assert!(show.join("unticked.bin").exists());
        assert_eq!(std::fs::read(show.join("replaced.bin")).unwrap(), b"mine");
    }
}
