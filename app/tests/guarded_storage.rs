//! Guarded opens against a real librqbit session and real folders.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use pixeltorrent::engine::{Backend, EngineError};
use pixeltorrent::guarded_storage::{file_id, folder_id, Expect, GuardedStorageFactory};
use pixeltorrent::peersession::{list_files_from_bytes, PeerSession, SessionConfig, Source};

#[path = "common/disk.rs"]
mod disk;
use disk::{link_dir, serve, snapshot, torrent_of, wait_until};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    /// The torrent's content folder the user already has.
    root: PathBuf,
    hash: String,
    torrent: Vec<u8>,
    /// Paths relative to `root`, in torrent order.
    files: Vec<String>,
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed ^ (i >> 9) as u8)
        .collect()
}

fn fixture(web_seed: bool) -> Fixture {
    let base = std::env::temp_dir().join(format!(
        "pt-guard-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&base);
    let show = base.join("host").join("Show");
    std::fs::create_dir_all(show.join("sub")).unwrap();
    std::fs::write(show.join("a.bin"), content(40_000, 1)).unwrap();
    std::fs::write(show.join("b.bin"), content(30_000, 2)).unwrap();
    std::fs::write(show.join("sub").join("c.bin"), content(20_000, 3)).unwrap();
    let seed = web_seed.then(|| format!("http://127.0.0.1:{}/", serve(base.join("host"))));
    let (torrent, hash) = torrent_of(&show, seed.as_deref());
    let files: Vec<String> = list_files_from_bytes(&torrent)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    let root = base.join("user").join("Show");
    for file in &files {
        std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        std::fs::copy(show.join(file), root.join(file)).unwrap();
    }
    Fixture {
        base,
        root,
        hash,
        torrent,
        files,
    }
}

impl Fixture {
    fn session(&self) -> PeerSession {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        backend.remember_source(
            &self.hash,
            Source::TorrentBytes {
                bytes: self.torrent.clone(),
            },
        );
        backend
    }

    fn index(&self, name: &str) -> usize {
        self.files
            .iter()
            .position(|f| Path::new(f).file_name().unwrap() == name)
            .unwrap()
    }

    /// Every file Protected, except the named ones.
    fn plan(&self, absent: &[&str], writable: &[&str]) -> Vec<Expect> {
        self.files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if absent.iter().any(|n| self.index(n) == i) {
                    return Expect::Absent;
                }
                let meta = std::fs::metadata(self.root.join(f)).unwrap();
                let (len, mtime) = (meta.len(), meta.modified().unwrap());
                let id = file_id(&std::fs::File::open(self.root.join(f)).unwrap()).unwrap();
                assert!(id.is_some(), "the test drive has file identities");
                if writable.iter().any(|n| self.index(n) == i) {
                    Expect::Writable { len, mtime, id }
                } else {
                    Expect::Protected { len, mtime, id }
                }
            })
            .collect()
    }
}

fn settle(handle: &Option<std::sync::Arc<librqbit::ManagedTorrent>>) {
    let handle = handle.as_ref().expect("handle");
    wait_until("the initial check", || {
        !matches!(
            handle.stats().state,
            librqbit::TorrentStatsState::Initializing { .. }
        )
    });
}

#[test]
fn an_open_leaves_existing_files_alone_and_creates_only_the_absent_one() {
    let f = fixture(false);
    std::fs::remove_file(f.root.join("b.bin")).unwrap();
    let before = snapshot(&f.root);
    let mut backend = f.session();
    let handle = backend
        .add_guarded(
            &f.hash,
            &f.root,
            folder_id(&f.root).unwrap(),
            f.plan(&["b.bin"], &["c.bin"]),
        )
        .unwrap();
    settle(&handle);
    let after = snapshot(&f.root);
    for (path, was) in &before {
        assert_eq!(&after[path], was, "{}", path.display());
    }
    assert_eq!(after.len(), before.len() + 1);
    assert!(f.root.join("b.bin").is_file());
}

#[test]
fn any_difference_from_the_plan_refuses_and_creates_nothing_and_a_retry_works() {
    type Change = fn(&Fixture);
    let changes: [(&str, Change); 8] = [
        ("changed", |f| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(f.root.join("a.bin"), content(40_000, 9)).unwrap();
        }),
        ("grown", |f| {
            std::fs::write(f.root.join("a.bin"), content(41_000, 1)).unwrap();
        }),
        ("writable replaced", |f| {
            std::fs::write(f.root.join("sub/c.bin"), b"someone else's file").unwrap();
        }),
        ("absent created", |f| {
            std::fs::write(f.root.join("b.bin"), b"new user file").unwrap();
        }),
        ("protected gone", |f| {
            std::fs::remove_file(f.root.join("a.bin")).unwrap();
        }),
        ("link at a file", |f| {
            std::fs::create_dir_all(f.base.join("elsewhere")).unwrap();
            std::fs::remove_file(f.root.join("a.bin")).unwrap();
            link_dir(&f.base.join("elsewhere"), &f.root.join("a.bin"));
        }),
        ("link at the absent path", |f| {
            std::fs::create_dir_all(f.base.join("elsewhere")).unwrap();
            link_dir(&f.base.join("elsewhere"), &f.root.join("b.bin"));
        }),
        ("link as parent folder", |f| {
            std::fs::rename(f.root.join("sub"), f.base.join("moved-sub")).unwrap();
            link_dir(&f.base.join("moved-sub"), &f.root.join("sub"));
        }),
    ];
    for (name, change) in changes {
        let f = fixture(false);
        std::fs::remove_file(f.root.join("b.bin")).unwrap();
        let plan = f.plan(&["b.bin"], &["c.bin"]);
        change(&f);
        let before = snapshot(&f.base);
        let mut backend = f.session();
        let err = backend
            .add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), plan)
            .err()
            .unwrap();
        assert!(matches!(err, EngineError::Refused(_)), "{name}: {err}");
        assert_eq!(snapshot(&f.base), before, "{name}: something changed");

        // A fresh look at the folder works in the same session.
        let _ = std::fs::remove_dir(f.root.join("a.bin"));
        // Unix removes a link to a folder as a file.
        if f.root.join("a.bin").is_symlink() {
            std::fs::remove_file(f.root.join("a.bin")).unwrap();
        }
        let _ = std::fs::remove_dir(f.root.join("b.bin"));
        let _ = std::fs::remove_file(f.root.join("b.bin"));
        if name == "link as parent folder" {
            let _ = std::fs::remove_dir(f.root.join("sub"));
            let _ = std::fs::remove_file(f.root.join("sub"));
            std::fs::rename(f.base.join("moved-sub"), f.root.join("sub")).unwrap();
        }
        let absent: Vec<&str> = ["a.bin", "b.bin"]
            .into_iter()
            .filter(|n| !f.root.join(n).exists())
            .collect();
        let handle = backend
            .add_guarded(
                &f.hash,
                &f.root,
                folder_id(&f.root).unwrap(),
                f.plan(&absent, &["c.bin"]),
            )
            .unwrap_or_else(|e| panic!("{name}: retry failed: {e}"));
        settle(&handle);
    }
}

#[test]
fn a_failure_halfway_leaves_the_empty_files_it_made_and_names_them() {
    let f = fixture(false);
    let (first, second) = (f.files[0].clone(), f.files[1].clone());
    std::fs::remove_file(f.root.join(&first)).unwrap();
    let mut perms = std::fs::metadata(f.root.join(&second))
        .unwrap()
        .permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(f.root.join(&second), perms.clone()).unwrap();
    let before = snapshot(&f.root);
    let name = |p: &str| {
        Path::new(p)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    let plan = f.plan(&[&name(&first)], &[&name(&second)]);
    let err = f
        .session()
        .add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), plan)
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Refused(_)), "{err}");
    assert!(err.to_string().contains(&name(&first)), "{err}");
    let mut after = snapshot(&f.root);
    let made = after.remove(&f.root.join(&first)).expect("left in place");
    assert_eq!(made.0, 0);
    assert!(after == before);
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(f.root.join(&second), perms).unwrap();
}

#[test]
fn a_torrent_already_in_the_session_is_not_reported_as_guarded() {
    let f = fixture(false);
    let mut backend = f.session();
    backend
        .add_guarded(
            &f.hash,
            &f.root,
            folder_id(&f.root).unwrap(),
            f.plan(&[], &[]),
        )
        .unwrap();
    let err = backend
        .add_guarded(
            &f.hash,
            &f.root,
            folder_id(&f.root).unwrap(),
            f.plan(&[], &[]),
        )
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Refused(_)), "{err}");
    // It was not this attempt's to remove.
    let again = backend.add_guarded(
        &f.hash,
        &f.root,
        folder_id(&f.root).unwrap(),
        f.plan(&[], &[]),
    );
    assert!(matches!(again, Err(EngineError::Refused(_))));
}

#[test]
fn a_second_open_keeps_the_modes_and_never_shrinks_or_removes() {
    use librqbit::storage::{StorageFactory, StorageFactoryExt, TorrentStorage};
    let f = fixture(false);
    let factory = GuardedStorageFactory::new(
        f.root.clone(),
        folder_id(&f.root).unwrap(),
        f.plan(&["b.bin"], &["c.bin"]),
        None,
    );
    std::fs::remove_file(f.root.join("b.bin")).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let session = rt
        .block_on(librqbit::Session::new_with_opts(
            f.base.join("default"),
            librqbit::SessionOptions {
                dht: None,
                listen: None,
                disable_trackers: true,
                ..Default::default()
            },
        ))
        .unwrap();
    let handle = rt
        .block_on(session.add_torrent(
            librqbit::AddTorrent::from_bytes(f.torrent.clone()),
            Some(librqbit::AddTorrentOptions {
                output_folder: Some(f.root.to_string_lossy().into_owned()),
                storage_factory: Some(factory.clone().boxed()),
                ..Default::default()
            }),
        ))
        .unwrap()
        .into_handle()
        .unwrap();
    settle(&Some(handle.clone()));

    let (a, c) = (f.index("a.bin"), f.index("c.bin"));
    let protected = std::fs::read(f.root.join("a.bin")).unwrap();
    let again = handle
        .with_metadata(|md| factory.create_and_init(handle.shared(), md))
        .unwrap()
        .unwrap();
    again.pwrite_all(a, 0, b"overwrite").unwrap();
    again.ensure_file_length(a, 10).unwrap();
    again.ensure_file_length(a, 90_000).unwrap();
    again.remove_file(a, Path::new("a.bin")).unwrap();
    assert_eq!(std::fs::read(f.root.join("a.bin")).unwrap(), protected);

    // No resizing at all: writes extend the file as far as they need.
    again.ensure_file_length(c, 5).unwrap();
    again.ensure_file_length(c, 90_000).unwrap();
    assert_eq!(
        std::fs::metadata(f.root.join("sub/c.bin")).unwrap().len(),
        20_000
    );
    again.pwrite_all(c, 1, b"new").unwrap();
    assert_eq!(
        &std::fs::read(f.root.join("sub/c.bin")).unwrap()[1..4],
        b"new"
    );

    let taken = again.take().unwrap();
    let mut buf = [0u8; 3];
    assert!(again.pwrite_all(c, 0, b"x").is_err());
    assert!(again.pread_exact(c, 1, &mut buf).is_err());
    taken.pread_exact(c, 1, &mut buf).unwrap();
    assert_eq!(&buf, b"new");
}

#[test]
fn a_download_fills_the_missing_file_and_leaves_the_protected_ones_untouched() {
    let f = fixture(true);
    let original = std::fs::read(f.root.join("b.bin")).unwrap();
    std::fs::remove_file(f.root.join("b.bin")).unwrap();
    let before = snapshot(&f.root);
    let mut backend = f.session();
    backend.set_web_seeds(true);
    let handle = backend
        .add_guarded(
            &f.hash,
            &f.root,
            folder_id(&f.root).unwrap(),
            f.plan(&["b.bin"], &[]),
        )
        .unwrap();
    // Guarded opens start paused.
    assert!(handle.as_ref().unwrap().is_paused());
    settle(&handle);
    backend.resume_torrent(&handle).unwrap();
    let h = handle.as_ref().unwrap();
    wait_until("the web seed download", || h.stats().finished);
    for (path, was) in &before {
        assert_eq!(&snapshot(&f.root)[path], was, "{}", path.display());
    }
    assert_eq!(std::fs::read(f.root.join("b.bin")).unwrap(), original);
}

#[test]
fn two_paths_of_one_file_are_only_accepted_when_both_are_kept() {
    for (writable, accepted) in [(&["b.bin"][..], false), (&[][..], true)] {
        let f = fixture(false);
        std::fs::remove_file(f.root.join("b.bin")).unwrap();
        std::fs::hard_link(f.root.join("a.bin"), f.root.join("b.bin")).unwrap();
        let before = snapshot(&f.base);
        // Alive until the check is done: dropping it stops the runtime.
        let mut backend = f.session();
        let added = backend.add_guarded(
            &f.hash,
            &f.root,
            folder_id(&f.root).unwrap(),
            f.plan(&[], writable),
        );
        match added {
            Ok(handle) => {
                assert!(accepted);
                settle(&handle);
            }
            Err(err) => {
                assert!(!accepted, "{err}");
                assert!(err.to_string().contains("same file"), "{err}");
            }
        }
        assert!(snapshot(&f.base) == before);
    }
}

/// Same length and modification time, another file: only identity tells.
#[test]
fn a_swapped_file_or_folder_that_looks_the_same_is_refused() {
    for swap_folder in [false, true] {
        let f = fixture(false);
        let plan = f.plan(&[], &["c.bin"]);
        let root_id = folder_id(&f.root).unwrap();
        let factory = GuardedStorageFactory::new(f.root.clone(), root_id, plan, None);
        let copy = |from: &Path, to: &Path| {
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
            let time = std::fs::metadata(from).unwrap().modified().unwrap();
            std::fs::File::options()
                .write(true)
                .open(to)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        let kept = f.base.join("kept");
        if swap_folder {
            // Hard links into a new folder keep every file identity the same.
            std::fs::rename(&f.root, &kept).unwrap();
            for file in &f.files {
                std::fs::create_dir_all(f.root.join(file).parent().unwrap()).unwrap();
                std::fs::hard_link(kept.join(file), f.root.join(file)).unwrap();
            }
        } else {
            std::fs::rename(f.root.join("sub/c.bin"), &kept).unwrap();
            copy(&kept, &f.root.join("sub/c.bin"));
        }
        let err = open(&f, factory).err().unwrap();
        assert!(err.contains("changed"), "{err}");
    }
}

fn open(f: &Fixture, factory: GuardedStorageFactory) -> Result<(), String> {
    use librqbit::storage::StorageFactoryExt;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let options = librqbit::SessionOptions {
        dht: None,
        listen: None,
        disable_trackers: true,
        ..Default::default()
    };
    let session = rt
        .block_on(librqbit::Session::new_with_opts(
            f.base.join("default"),
            options,
        ))
        .unwrap();
    rt.block_on(session.add_torrent(
        librqbit::AddTorrent::from_bytes(f.torrent.clone()),
        Some(librqbit::AddTorrentOptions {
            output_folder: Some(f.root.to_string_lossy().into_owned()),
            storage_factory: Some(factory.boxed()),
            paused: true,
            ..Default::default()
        }),
    ))
    .map(|_| ())
    .map_err(|e| format!("{e:#}"))
}

#[test]
fn the_old_have_list_is_dropped_only_after_the_plan_was_accepted() {
    let f = fixture(false);
    let dir = f.base.join("fastresume");
    std::fs::create_dir_all(&dir).unwrap();
    let have = dir.join(format!("{}.bitv", f.hash));
    std::fs::write(&have, b"stale").unwrap();
    let config = SessionConfig {
        enable_incoming: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        fastresume_dir: Some(dir),
        ..SessionConfig::default()
    };
    let mut backend = PeerSession::new_with_config(f.base.join("default"), config).unwrap();
    backend.remember_source(
        &f.hash,
        Source::TorrentBytes {
            bytes: f.torrent.clone(),
        },
    );
    let good = f.plan(&[], &[]);
    let mut bad = good.clone();
    bad[0] = Expect::Absent;
    assert!(backend
        .add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), bad)
        .is_err());
    assert_eq!(std::fs::read(&have).unwrap(), b"stale");
    let handle = backend
        .add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), good)
        .unwrap();
    settle(&handle);
    assert!(std::fs::read(&have).map_or(true, |now| now != b"stale"));
}

#[test]
fn a_plan_for_another_file_list_is_refused() {
    let f = fixture(false);
    let mut plan = f.plan(&[], &[]);
    plan.pop();
    let mut backend = f.session();
    let added = backend.add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), plan);
    let err = added.err().expect("refused").to_string();
    assert!(err.contains("file list"), "{err}");
}

/// librqbit believes a have-list that claims nothing without reading a byte.
#[test]
fn a_have_list_from_the_old_place_is_not_believed() {
    let f = fixture(false);
    let dir = f.base.join("fastresume");
    std::fs::create_dir_all(&dir).unwrap();
    let info = librqbit::torrent_from_bytes(&f.torrent).unwrap();
    let pieces = info.info.data.validate().unwrap().lengths().total_pieces() as usize;
    std::fs::write(
        dir.join(format!("{}.bitv", f.hash)),
        vec![0; pieces.div_ceil(8)],
    )
    .unwrap();
    let config = SessionConfig {
        enable_incoming: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        fastresume_dir: Some(dir),
        ..SessionConfig::default()
    };
    let mut backend = PeerSession::new_with_config(f.base.join("default"), config).unwrap();
    backend.remember_source(
        &f.hash,
        Source::TorrentBytes {
            bytes: f.torrent.clone(),
        },
    );
    let plan = f.plan(&[], &[]);
    let handle = backend
        .add_guarded(&f.hash, &f.root, folder_id(&f.root).unwrap(), plan)
        .unwrap();
    settle(&handle);
    assert!(handle.as_ref().unwrap().stats().finished);
}
