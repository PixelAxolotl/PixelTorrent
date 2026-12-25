//! Removing with data deletes the torrent's own files and nothing else, with a
//! real librqbit session and real folders.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use pixeltorrent::commands::{
    removal_choice, remove_chosen_begin, remove_jobs_begin, remove_jobs_with_history, HeldMessages,
    LocationMode,
};
use pixeltorrent::engine::{AddOptions, Engine, EngineCaps, JobState};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::reattach::{silence_drive_for_test, wake_drive_for_test};
use pixeltorrent::store::{ContentLayout, Store};
use pixeltorrent::verification;

#[path = "common/disk.rs"]
mod disk;
use disk::{link_dir, torrent_in_order, wait_until};
#[path = "common/location.rs"]
mod location;
use location::set_location;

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

/// Nothing can delete the file until this is dropped.
struct Undeletable {
    #[cfg(windows)]
    _open: std::fs::File,
    #[cfg(unix)]
    folder: PathBuf,
}

impl Undeletable {
    #[cfg(windows)]
    fn new(file: &Path) -> Self {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared for reading and writing, not for deleting.
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(file);
        Self {
            _open: open.unwrap(),
        }
    }

    #[cfg(unix)]
    fn new(file: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let folder = file.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        Self { folder }
    }
}

#[cfg(unix)]
impl Drop for Undeletable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&self.folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn a_file_that_stays_behind_does_not_count_as_a_torrent_that_stayed() {
    let mut world = World::new();
    let first = world.add(&two(), None);
    let files = [("e.bin", content(20_000, 5))];
    write(&world.base.join("free/Show/e.bin"), &files[0].1);
    let (bytes, second) = torrent_in_order(&files, None);
    world
        .engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes });
    let dir = world.base.join("free").to_string_lossy().into_owned();
    world
        .engine
        .add(second.clone(), "Show".to_owned(), dir)
        .unwrap();
    let engine = &mut world.engine;
    wait_until("checked", || {
        engine.tick_elapsed(1);
        engine.jobs().iter().all(|j| j.state == JobState::Done)
    });

    let held = Undeletable::new(&world.show().join("a.bin"));
    let ids = [first, second];
    let report = remove_jobs_with_history(&mut world.engine, &world.store, &ids, true).unwrap();
    drop(held);
    assert!(world.engine.jobs().is_empty());
    let text = report.text().unwrap();
    let start = "Removed 2 torrents, but could not delete 1 file(s) in ";
    assert!(text.starts_with(start), "{text}");

    // One torrent, and one that was not in the list.
    let again = world.add(&two(), None);
    let held = Undeletable::new(&world.show().join("a.bin"));
    let ids = [again, "nosuch".to_owned()];
    let report = remove_jobs_with_history(&mut world.engine, &world.store, &ids, true).unwrap();
    drop(held);
    let text = report.text().unwrap();
    assert!(text.starts_with("Removed 1 of 2; 1 failed: "), "{text}");
    assert!(
        text.contains(". Also: could not delete 1 file(s)"),
        "{text}"
    );

    let again = world.add(&two(), None);
    let held = Undeletable::new(&world.show().join("a.bin"));
    let ids = [again];
    let report = remove_jobs_with_history(&mut world.engine, &world.store, &ids, true).unwrap();
    drop(held);
    let text = report.text().unwrap();
    assert!(
        text.starts_with("Removed, but could not delete 1 file(s)"),
        "{text}"
    );
}

#[test]
fn a_file_that_cannot_be_deleted_is_counted_and_the_rest_still_go() {
    let mut world = World::new();
    let hash = world.add(&two(), None);
    let stuck = world.show().join("a.bin");
    let held = Undeletable::new(&stuck);

    let err = world.engine.remove(&hash, true).unwrap_err().to_string();

    drop(held);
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

/// The message lock is taken by Lock now and by every status update.
#[cfg(debug_assertions)]
#[test]
fn files_are_never_deleted_while_a_lock_is_held() {
    use pixeltorrent::lockcheck::{lock, Lock};
    let mut world = World::new();
    let hash = world.add(&two(), None);
    let pending = remove_jobs_begin(&mut world.engine, &world.store, &[hash], true).unwrap();
    let held = Mutex::new(HeldMessages::default());
    let run = || lock(Lock::Held, &held).hold_removal(pending.finish());
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).expect_err("refused");
    let text = panic.downcast_ref::<String>().unwrap();
    assert!(text.contains("Held is held"), "{text}");
    assert!(world.show().join("a.bin").exists());
}

/// While the question is open the torrent is removed and added again, now over
/// files in another folder.
#[test]
fn a_torrent_added_again_while_the_question_is_open_is_left_alone() {
    for delete in [true, false] {
        let mut world = World::new();
        let hash = world.add(&two(), None);
        let other = world.base.join("other/Show");
        for (name, data) in two() {
            write(&other.join(name), &data);
        }
        let ids = std::slice::from_ref(&hash);
        let (chosen, names) = removal_choice(&world.engine, ids);
        assert_eq!(names, ["Show"]);
        let ctx = world.engine.recheck_context(&hash).unwrap();

        world.engine.remove(&hash, false).unwrap();
        let (torrent, _) = torrent_in_order(&two(), None);
        let source = Source::TorrentBytes { bytes: torrent };
        world.engine.backend().remember_source(&hash, source);
        let dir = other.parent().unwrap().to_string_lossy().into_owned();
        world
            .engine
            .add(hash.clone(), "Show".to_owned(), dir)
            .unwrap();
        wait_until("checked", || {
            world.engine.tick_elapsed(1);
            world.engine.jobs()[0].state == JobState::Done
        });

        let pending =
            remove_chosen_begin(&mut world.engine, &world.store, &chosen, delete).unwrap();
        let report = pending.finish();
        assert_eq!(report.removed, 0);
        let text = report.text().unwrap();
        assert!(
            text.contains("\"Show\" was removed and added again"),
            "{text}"
        );
        assert!(!world.gone(&hash));
        for (name, data) in two() {
            assert_eq!(std::fs::read(other.join(name)).unwrap(), data);
        }

        // The same for a recheck that started before.
        let report =
            verification::verify_torrent(&ctx.bytes, &ctx.content_dir, ctx.selected.as_ref());
        let late = world.engine.apply_recheck(&ctx, &report.unwrap());
        assert!(late.unwrap_err().to_string().contains("added again"));

        let (chosen, _) = removal_choice(&world.engine, ids);
        let pending =
            remove_chosen_begin(&mut world.engine, &world.store, &chosen, delete).unwrap();
        assert_eq!(pending.finish().removed, 1);
        assert_eq!(other.join("a.bin").exists(), !delete);
    }
}

/// The first drive takes long, and meanwhile someone puts files of their own
/// where the second torrent had its files.
#[test]
fn files_that_come_in_place_of_the_torrents_are_left() {
    let mut world = World::new();
    let first = world.add(&two(), None);
    let files = [
        ("moved.bin", content(20_000, 5)),
        ("written.bin", content(20_000, 6)),
        ("left.bin", content(20_000, 7)),
    ];
    let free = world.base.join("free");
    for (name, data) in &files {
        write(&free.join("Show").join(name), data);
    }
    let (torrent, second) = torrent_in_order(&files, None);
    let source = Source::TorrentBytes { bytes: torrent };
    world.engine.backend().remember_source(&second, source);
    let dir = free.to_string_lossy().into_owned();
    world
        .engine
        .add(second.clone(), "Show".to_owned(), dir)
        .unwrap();
    wait_until("checked", || {
        world.engine.tick_elapsed(1);
        let jobs = world.engine.jobs();
        jobs.iter().all(|j| j.state == JobState::Done)
    });

    silence_drive_for_test(world.save());
    let ids = [first, second];
    let pending = remove_jobs_begin(&mut world.engine, &world.store, &ids, true).unwrap();
    wait_until("the free drive answers", || pending.noted_for_test() == 1);
    let delete = std::thread::spawn(|| pending.finish());
    let show = free.join("Show");
    let mine = content(20_000, 9);
    write(&free.join("mine.bin"), &mine);
    std::fs::rename(free.join("mine.bin"), show.join("moved.bin")).unwrap();
    write(&show.join("written.bin"), b"my own notes");
    wake_drive_for_test(&world.save());

    let text = delete.join().unwrap().text().unwrap();
    assert!(text.contains("not the ones the torrent had"), "{text}");
    assert!(text.contains(&*show.to_string_lossy()), "{text}");
    assert!(std::fs::read(show.join("moved.bin")).unwrap() == mine);
    let written = std::fs::read(show.join("written.bin")).unwrap();
    assert_eq!(written, b"my own notes");
    assert!(!show.join("left.bin").exists());
    assert!(!world.show().exists());
}

/// Nobody can say which files were there before a drive answered; one that was
/// put there since the removal is left, even if the file itself is old.
#[test]
fn a_file_put_there_before_a_slow_drive_answers_is_left() {
    let mut world = World::new();
    let mine = world.save().join("mine.bin");
    write(&mine, b"old, and mine");
    let hash = world.add(&two(), None);
    silence_drive_for_test(world.save());
    let pending = remove_jobs_begin(&mut world.engine, &world.store, &[hash], true).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2_200));
    std::fs::rename(&mine, world.show().join("a.bin")).unwrap();
    wake_drive_for_test(&world.save());

    let text = pending.finish().text().unwrap();
    assert!(text.contains("not the ones the torrent had"), "{text}");
    let kept = std::fs::read(world.show().join("a.bin")).unwrap();
    assert_eq!(kept, b"old, and mine");
    assert!(!world.show().join("sub").exists());
}

#[test]
fn files_still_being_written_at_the_removal_are_deleted_also_on_a_slow_drive() {
    let mut world = World::new();
    let host = world.base.join("host");
    let files = [
        ("a.bin", content(24 << 20, 1)),
        ("sub/b.bin", content(20_000, 2)),
    ];
    for (name, data) in &files {
        write(&host.join("Show").join(name), data);
    }
    let url = format!("http://127.0.0.1:{}/", disk::serve(host));
    world.engine.backend().set_web_seeds(true);
    let (torrent, hash) = torrent_in_order(&files, Some(&url));
    let source = Source::TorrentBytes { bytes: torrent };
    world.engine.backend().remember_source(&hash, source);
    let dir = world.save().to_string_lossy().into_owned();
    world
        .engine
        .add(hash.clone(), "Show".to_owned(), dir)
        .unwrap();
    wait_until("part of it is here", || {
        world.engine.tick_elapsed(1);
        let job = &world.engine.jobs()[0];
        job.state == JobState::Active && job.downloaded_bytes > 0
    });

    silence_drive_for_test(world.save());
    let pending = remove_jobs_begin(&mut world.engine, &world.store, &[hash], true).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2_200));
    wake_drive_for_test(&world.save());
    assert_eq!(pending.finish().text(), None);
    assert!(!world.show().exists());
}

/// The app can close before the result of a delete is on screen.
#[test]
fn a_delete_the_user_saw_no_result_of_is_told_at_the_next_start() {
    let mut world = World::new();
    // What the next start tells, once the window can be seen.
    let told = |world: &World| {
        let store = Store::open(world.base.join("store")).unwrap();
        let mut held = HeldMessages::default();
        held.hold_notes(store.removal_notes());
        assert_eq!(held.show(false), None, "locked, or in the tray");
        let shown = held.show(true).unwrap_or_default();
        assert!(store.removal_notes().is_empty(), "told once");
        shown
    };

    // It closes, or is killed, before the delete is done.
    let hash = world.add(&two(), None);
    let ids = std::slice::from_ref(&hash);
    drop(remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap());
    let note = told(&world);
    assert_eq!(note.lines().count(), 1);
    assert!(note.contains("Show") && note.contains("still being deleted"));

    // The delete is done, but leaves something and nobody has seen that.
    let hash = world.add(&two(), None);
    let mine = world.show().join("mine.txt");
    write(&mine, b"keep me");
    let ids = std::slice::from_ref(&hash);
    let begin = |world: &mut World, ids| {
        remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap()
    };
    let report = begin(&mut world, ids).finish();
    assert_eq!(told(&world), report.text().unwrap());

    // Held while locked: closing the app now must not lose it.
    let hash = world.add(&two(), None);
    let report = begin(&mut world, std::slice::from_ref(&hash)).finish();
    let text = report.text();
    let mut held = HeldMessages::default();
    held.hold_removal(report);
    assert_eq!(held.show(false), None);
    assert_eq!(world.store.removal_notes().len(), 1);
    // Seen, or nothing to see.
    assert_eq!(held.show(true), text);
    assert!(told(&world).is_empty());
    std::fs::remove_file(mine).unwrap();
    let hash = world.add(&two(), None);
    let report = begin(&mut world, std::slice::from_ref(&hash)).finish();
    assert_eq!(report.text(), None);
    assert!(told(&world).is_empty());
}

/// The drive can take for ever, so files go after the locks are free. Until then
/// nothing may put new files in the same place.
#[test]
fn a_torrent_added_again_waits_for_the_delete_of_its_old_files() {
    let mut world = World::new();
    let host = world.base.join("host");
    for (name, data) in two() {
        write(&host.join("Show").join(name), &data);
    }
    let url = format!("http://127.0.0.1:{}/", disk::serve(host));
    world.engine.backend().set_web_seeds(true);
    let hash = world.add(&two(), None);
    let ids = std::slice::from_ref(&hash);
    let pending = remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap();
    assert!(world.gone(&hash) && world.engine.is_deleting());
    assert!(world.show().join("a.bin").exists());

    let (torrent, _) = torrent_in_order(&two(), Some(&url));
    world
        .engine
        .backend()
        .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
    let save = world.save().to_string_lossy().into_owned();
    world
        .engine
        .add(hash.clone(), "Show".to_owned(), save)
        .unwrap();
    for _ in 0..20 {
        world.engine.tick_elapsed(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(world.engine.jobs()[0].state, JobState::Queued);
    // Locate and moves see the place as taken too.
    let taken = world.engine.other_folders(&hash);
    assert_eq!(taken[0].dir, world.show());

    let report = pending.finish();
    assert_eq!(report.text(), None);
    assert!(!world.show().exists() && !world.engine.is_deleting());
    let engine = &mut world.engine;
    wait_until("downloaded again", || {
        engine.tick_elapsed(1);
        engine.jobs()[0].state == JobState::Done
    });
    for (name, data) in two() {
        assert_eq!(std::fs::read(world.show().join(name)).unwrap(), data);
    }
}

/// The same folder by another name: `alias` leads to the save folder.
#[test]
fn a_torrent_added_through_a_link_waits_for_the_delete_of_the_files_there() {
    let mut world = World::new();
    let alias = world.base.join("alias");
    link_dir(&world.save(), &alias);
    let host = world.base.join("host");
    let mine = [("a.bin", two()[0].1.clone())];
    write(&host.join("Show/a.bin"), &mine[0].1);
    let url = format!("http://127.0.0.1:{}/", disk::serve(host));
    world.engine.backend().set_web_seeds(true);
    let first = world.add(&two(), None);
    let ids = std::slice::from_ref(&first);
    let pending = remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap();

    let (torrent, second) = torrent_in_order(&mine, Some(&url));
    let elsewhere = [("e.bin", content(20_000, 5))];
    write(&world.base.join("free/Show/e.bin"), &elsewhere[0].1);
    let (other, third) = torrent_in_order(&elsewhere, None);
    for (hash, bytes, dir) in [
        (&second, torrent, alias.clone()),
        (&third, other, world.base.join("free")),
    ] {
        world
            .engine
            .backend()
            .remember_source(hash, Source::TorrentBytes { bytes });
        let dir = dir.to_string_lossy().into_owned();
        let options = AddOptions {
            layout: ContentLayout::Subfolder,
            ..Default::default()
        };
        world
            .engine
            .add_with_options(hash.clone(), "Show".to_owned(), dir, options)
            .unwrap();
    }
    let state = |engine: &Engine<PeerSession>, hash: &str| {
        let jobs = engine.jobs();
        jobs.iter().find(|j| j.id == hash).unwrap().state
    };
    let engine = &mut world.engine;
    wait_until("a torrent in another place starts anyway", || {
        engine.tick_elapsed(1);
        state(engine, &third) == JobState::Done
    });
    for _ in 0..20 {
        engine.tick_elapsed(1);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(state(engine, &second), JobState::Queued);

    assert_eq!(pending.finish().text(), None);
    wait_until("downloaded", || {
        engine.tick_elapsed(1);
        state(engine, &second) == JobState::Done
    });
    assert!(std::fs::read(world.show().join("a.bin")).unwrap() == mine[0].1);
    disk::unlink_dir(&alias);
}

/// A drive that answers only after the time a lookup is waited for: what it says
/// then still counts, for the place of the delete and for that of the torrent.
#[test]
fn a_late_answer_about_the_place_of_a_torrent_still_counts() {
    let late = |same_place: bool| {
        let mut world = World::new();
        let real = world.base.join("real");
        if same_place {
            std::fs::rename(world.save(), &real).unwrap();
            link_dir(&real, &world.save());
        }
        let first = world.add(&two(), None);
        let ids = std::slice::from_ref(&first);
        let pending = remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap();
        wait_until("the files are noted", || pending.noted_for_test() == 1);

        let files = [("a.bin", two()[0].1.clone())];
        let (dir, silent) = if same_place {
            // Only the name that the delete goes by is silent.
            (real, world.save())
        } else {
            let dir = world.base.join("second");
            write(&dir.join("Show/a.bin"), &files[0].1);
            (dir.clone(), dir)
        };
        silence_drive_for_test(silent.clone());
        let (bytes, second) = torrent_in_order(&files, None);
        let engine = &mut world.engine;
        engine
            .backend()
            .remember_source(&second, Source::TorrentBytes { bytes });
        let options = AddOptions {
            layout: ContentLayout::Subfolder,
            ..Default::default()
        };
        let to = dir.to_string_lossy().into_owned();
        engine
            .add_with_options(second, "Show".to_owned(), to, options)
            .unwrap();
        // This asks the drives.
        engine.tick_elapsed(1);
        std::thread::sleep(std::time::Duration::from_millis(10_500));
        wake_drive_for_test(&silent);
        std::thread::sleep(std::time::Duration::from_millis(1_000));
        if same_place {
            for _ in 0..20 {
                engine.tick_elapsed(1);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(engine.jobs()[0].state, JobState::Queued);
        } else {
            wait_until("it starts before the delete is done", || {
                engine.tick_elapsed(1);
                engine.jobs()[0].state == JobState::Done
            });
        }
        assert!(engine.is_deleting());
        assert_eq!(pending.finish().text(), None);
        if same_place {
            disk::unlink_dir(&world.save());
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(|| late(true));
        scope.spawn(|| late(false));
    });
}

/// Deleting from a drive that is offline must not hold up the other drives.
#[test]
fn a_delete_on_a_drive_that_does_not_answer_stops_no_torrent_elsewhere() {
    let mut world = World::new();
    let first = world.add(&two(), None);
    silence_drive_for_test(world.save());
    let ids = std::slice::from_ref(&first);
    let _pending = remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap();

    let files = [("e.bin", content(20_000, 5))];
    write(&world.base.join("free/Show/e.bin"), &files[0].1);
    let (torrent, second) = torrent_in_order(&files, None);
    let engine = &mut world.engine;
    engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes: torrent });
    let free = world.base.join("free").to_string_lossy().into_owned();
    engine.add(second.clone(), "Show".to_owned(), free).unwrap();
    wait_until("a torrent on another drive starts", || {
        engine.tick_elapsed(1);
        engine.jobs()[0].state == JobState::Done
    });
    let save = world.save();
    let engine = Mutex::new(world.engine);
    let to = |dir: PathBuf| {
        let dir = dir.to_string_lossy().into_owned();
        set_location(&engine, &world.store, &second, &dir, LocationMode::Move)
    };
    to(world.base.join("moved")).unwrap();
    // By its name the place is still taken.
    let refused = to(save).unwrap_err().message;
    assert!(refused.contains("still being deleted"), "{refused}");
}

/// Its folder could be the one being deleted, by another name.
#[test]
fn a_torrent_whose_own_drive_does_not_answer_waits_for_the_delete() {
    let mut world = World::new();
    let first = world.add(&two(), None);
    let ids = std::slice::from_ref(&first);
    let _pending = remove_jobs_begin(&mut world.engine, &world.store, ids, true).unwrap();

    let dead = world.base.join("dead");
    silence_drive_for_test(dead.clone());
    let engine = &mut world.engine;
    let mut hashes = Vec::new();
    for (dir, seed) in [(dead, 6), (world.base.join("free"), 7)] {
        let files = [("e.bin", content(20_000, seed))];
        write(&dir.join("Show/e.bin"), &files[0].1);
        let (torrent, hash) = torrent_in_order(&files, None);
        engine
            .backend()
            .remember_source(&hash, Source::TorrentBytes { bytes: torrent });
        let dir = dir.to_string_lossy().into_owned();
        engine.add(hash.clone(), "Show".to_owned(), dir).unwrap();
        hashes.push(hash);
    }
    let state = |engine: &Engine<PeerSession>, hash: &str| {
        let jobs = engine.jobs();
        jobs.iter().find(|j| j.id == hash).unwrap().state
    };
    wait_until("the other drive goes on", || {
        engine.tick_elapsed(1);
        state(engine, &hashes[1]) == JobState::Done
    });
    // Longer than a lookup may take.
    for _ in 0..120 {
        engine.tick_elapsed(1);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(state(engine, &hashes[0]), JobState::Queued);
}

#[test]
fn a_move_through_a_link_into_a_folder_that_is_being_deleted_is_refused() {
    let mut world = World::new();
    let alias = world.base.join("alias");
    link_dir(&world.save(), &alias);
    let first = world.add(&two(), None);
    let removal = world.engine.remove_begin(&first, true).unwrap();
    let files = [("c.bin", content(20_000, 3))];
    let from = world.base.join("elsewhere");
    write(&from.join("Show/c.bin"), &files[0].1);
    let (torrent, second) = torrent_in_order(&files, None);
    world
        .engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes: torrent });
    let from = from.to_string_lossy().into_owned();
    world
        .engine
        .add(second.clone(), "Show".to_owned(), from)
        .unwrap();
    wait_until("open", || {
        world.engine.tick_elapsed(1);
        world.engine.jobs()[0].state == JobState::Done
    });
    let engine = Mutex::new(world.engine);
    let to = |dir: PathBuf| {
        let dir = dir.to_string_lossy().into_owned();
        set_location(&engine, &world.store, &second, &dir, LocationMode::Move)
    };
    let refused = to(alias.clone()).unwrap_err().message;
    assert!(refused.contains("still being deleted"), "{refused}");
    to(world.base.join("free")).unwrap();
    assert_eq!(removal.finish().unwrap(), None);
    to(alias.clone()).unwrap();
    disk::unlink_dir(&alias);
}

#[test]
fn a_move_into_a_folder_that_is_being_deleted_is_refused() {
    let mut world = World::new();
    let first = world.add(&two(), None);
    let removal = world.engine.remove_begin(&first, true).unwrap();

    let elsewhere = world.base.join("elsewhere");
    let files = [("c.bin", content(20_000, 3))];
    write(&elsewhere.join("Show/c.bin"), &files[0].1);
    let (torrent, second) = torrent_in_order(&files, None);
    world
        .engine
        .backend()
        .remember_source(&second, Source::TorrentBytes { bytes: torrent });
    let from = elsewhere.to_string_lossy().into_owned();
    world
        .engine
        .add(second.clone(), "Show".to_owned(), from)
        .unwrap();
    let save = world.save().to_string_lossy().into_owned();
    let refused = world.engine.relocate_begin(&second, &save).unwrap_err();
    assert!(refused.to_string().contains("still being deleted"));

    assert_eq!(removal.finish().unwrap(), None);
    world.engine.relocate_begin(&second, &save).unwrap();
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum Swap {
    /// Another file gets the name.
    Renamed,
    /// Other bytes in the same file, as some copy tools do.
    Overwritten,
}

/// Put a file of exactly the same length in the place of `path`.
fn swap(world: &World, path: &Path, how: Swap, data: &[u8]) {
    assert_eq!(std::fs::metadata(path).unwrap().len(), data.len() as u64);
    match how {
        Swap::Renamed => {
            let other = world.base.join("other.bin");
            std::fs::write(&other, data).unwrap();
            std::fs::rename(&other, path).unwrap();
        }
        Swap::Overwritten => std::fs::write(path, data).unwrap(),
    }
}

/// Between the last start and the answer to the Delete data question.
#[test]
fn a_file_of_the_same_size_in_place_of_the_torrents_is_not_deleted() {
    let mine = content(20_000, 9);
    for how in [Swap::Renamed, Swap::Overwritten] {
        for open in [true, false] {
            let (mut world, hash) = match open {
                true => {
                    let mut world = World::new();
                    let hash = world.add(&two(), None);
                    (world, hash)
                }
                false => not_open(&two(), None, serde_json::json!({ "paused": true })),
            };
            let at = world.show().join("a.bin");
            swap(&world, &at, how, &mine);

            let note = world.engine.remove(&hash, true).unwrap().expect("a note");

            assert!(note.contains("not the ones"), "{how:?} {open}: {note}");
            assert!(std::fs::read(&at).unwrap() == mine, "{how:?} {open}");
            assert!(!world.show().join("sub").exists(), "{how:?} {open}");
        }
    }
}

/// Replaced while the app was closed, and opened again since.
#[test]
fn a_file_replaced_before_the_last_start_is_not_deleted_either() {
    let mine = content(20_000, 9);
    for how in [Swap::Renamed, Swap::Overwritten] {
        let (mut world, hash) = not_open(&two(), None, serde_json::json!({}));
        let at = world.show().join("a.bin");
        swap(&world, &at, how, &mine);
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(world.base.join("default"), config).unwrap();
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        world.engine = Engine::new(backend, world.store.clone(), caps);
        world.engine.load_resumes().unwrap();
        wait_until("opened and checked", || {
            world.engine.tick_elapsed(1);
            let job = &world.engine.jobs()[0];
            job.state == JobState::Active && job.downloaded_bytes > 0
        });
        // What is known has to last for another start.
        world.engine.save_all().unwrap();

        let note = world.engine.remove(&hash, true).unwrap().expect("a note");

        assert!(note.contains("not the ones"), "{how:?}: {note}");
        assert!(std::fs::read(&at).unwrap() == mine, "{how:?}");
        assert!(!world.show().join("sub").exists(), "{how:?}");
    }
}

/// The same bytes in another file: restored from a backup, or on a new drive.
#[test]
fn a_copy_of_the_torrents_own_file_is_deleted() {
    let data = two();
    for open in [true, false] {
        let (mut world, hash) = match open {
            true => {
                let mut world = World::new();
                let hash = world.add(&data, None);
                (world, hash)
            }
            false => not_open(&data, None, serde_json::json!({ "paused": true })),
        };
        for (name, bytes) in &data {
            swap(&world, &world.show().join(name), Swap::Renamed, bytes);
        }
        assert_eq!(world.engine.remove(&hash, true).unwrap(), None, "{open}");
        assert!(!world.show().exists(), "{open}");
    }
}

/// Killed while downloading: the last save is older than the last write.
#[test]
fn an_unfinished_file_written_after_the_last_save_is_still_the_torrents() {
    let data = two();
    let saved = serde_json::json!({
        "paused": true, "completed_at": null, "finished": false,
        "progress": [16_384, 20_000],
    });
    let (mut world, hash) = not_open(&data, None, saved);
    let at = world.show().join("a.bin");
    let mut half = data[0].1.clone();
    half[17_000..].fill(0);
    swap(&world, &at, Swap::Overwritten, &half);
    assert_eq!(world.engine.remove(&hash, true).unwrap(), None);
    assert!(!world.show().exists());
}

/// Unticked at the last start, ticked again before it was opened: the app makes
/// the file itself, so an unfinished one is the torrent's.
#[test]
fn an_unfinished_file_ticked_after_a_restart_is_deleted() {
    let mut world = World::new();
    // Whole pieces only, so that nothing of b.bin is written with a.bin.
    let files = [("a.bin", content(32_768, 1)), ("b.bin", content(49_152, 2))];
    let host = world.base.join("host");
    write(&host.join("Show/a.bin"), &files[0].1);
    // Only the first piece of it can be had.
    let mut broken = files[1].1.clone();
    broken[16_384..].fill(0);
    write(&host.join("Show/b.bin"), &broken);
    let url = format!("http://127.0.0.1:{}/", disk::serve(host));
    let (bytes, hash) = torrent_in_order(&files, Some(&url));
    let backend = world.engine.backend();
    backend.set_web_seeds(true);
    backend.remember_source(&hash, Source::TorrentBytes { bytes });
    let options = AddOptions {
        only_files: Some([0].into()),
        layout: ContentLayout::Subfolder,
        ..Default::default()
    };
    let save = world.save().to_string_lossy().into_owned();
    world
        .engine
        .add_with_options(hash.clone(), "Show".to_owned(), save, options)
        .unwrap();
    wait_until("a.bin is there", || {
        world.engine.tick_elapsed(1);
        world.engine.jobs()[0].state == JobState::Done
    });
    let ticked = world.show().join("b.bin");
    assert!(!ticked.exists());
    world.engine.pause(&hash).unwrap();
    world.engine.save_all().unwrap();

    let config = SessionConfig {
        enable_incoming: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        ..SessionConfig::default()
    };
    let backend = PeerSession::new_with_config(world.base.join("default"), config).unwrap();
    backend.set_web_seeds(true);
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    world.engine = Engine::new(backend, world.store.clone(), caps);
    let engine = &mut world.engine;
    engine.load_resumes().unwrap();
    engine.set_only_files(&hash, [0, 1].into()).unwrap();
    engine.resume(&hash).unwrap();
    wait_until("part of b.bin is there", || {
        engine.tick_elapsed(1);
        let has = std::fs::read(&ticked).unwrap_or_default();
        has.len() > 16_384 && has[..16_384] == files[1].1[..16_384]
    });
    assert!(std::fs::read(&ticked).unwrap() != files[1].1);
    // Windows notes the last write when the file is closed, so only now.
    std::thread::sleep(std::time::Duration::from_millis(2_500));

    assert_eq!(engine.remove(&hash, true).unwrap(), None);
    assert!(!world.show().exists());
}
