//! Locate and Download again against a real librqbit session and real folders.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pixeltorrent::automation::Automation;
use pixeltorrent::autorun::handle_completions;
use pixeltorrent::commands::{resume_job, toggle_pause_all, LocationMode};
use pixeltorrent::engine::{
    folder_clash, AddOptions, Checked, Engine, EngineCaps, Job, JobState, OtherFolder,
};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::quiet::{NoticeTracker, QuietPrefs};
use pixeltorrent::reattach::{
    check_folder, reattach, set_lookup_limit_for_test, silence_drive_for_test, wake_drive_for_test,
    Action,
};
use pixeltorrent::store::{ContentLayout, Store};

#[path = "common/disk.rs"]
mod disk;
use disk::{
    link_dir, make_unreadable, serve, snapshot, torrent_in_order, unlink_dir, wait_or, wait_until,
};
#[path = "common/location.rs"]
mod location;
use location::set_location;

static NEXT: AtomicU64 = AtomicU64::new(0);

type Files = Vec<(&'static str, Vec<u8>)>;

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed ^ (i >> 9) as u8)
        .collect()
}

/// Every file starts on a piece boundary, so no piece is shared.
fn aligned() -> Files {
    vec![
        ("a.bin", content(32_768, 1)),
        ("b.bin", content(49_152, 2)),
        ("c.bin", content(16_384, 3)),
    ]
}

/// 16 KiB pieces: a = 0..=2, b = 2..=4, c = 4..=5.
fn three() -> Files {
    vec![
        ("a.bin", content(40_000, 1)),
        ("b.bin", content(30_000, 2)),
        ("c.bin", content(20_000, 3)),
    ]
}

struct Case {
    base: PathBuf,
    files: Files,
    torrent: Vec<u8>,
    hash: String,
    web_seed: bool,
}

struct Held {
    paused: bool,
    layout: ContentLayout,
    selected: Option<Vec<usize>>,
    /// Saved per-file progress; `None` saves none at all.
    progress: Option<Vec<u64>>,
}

impl Case {
    fn new(files: Files, web_seed: bool) -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-reattach-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = pixeltorrent::reattach::real_path(&base).unwrap();
        let host = base.join("host");
        let seed = web_seed.then(|| format!("http://127.0.0.1:{}/", serve(host.clone())));
        for (name, data) in &files {
            write(&host.join("Show").join(name), data);
        }
        let (torrent, hash) = torrent_in_order(&files, seed.as_deref());
        Self {
            base,
            files,
            torrent,
            hash,
            web_seed,
        }
    }

    fn full(&self) -> Vec<u64> {
        self.files.iter().map(|(_, d)| d.len() as u64).collect()
    }

    fn complete(&self) -> Held {
        Held {
            paused: false,
            layout: ContentLayout::Subfolder,
            selected: None,
            progress: Some(self.full()),
        }
    }

    /// Not in `base`, whose every file the tests compare.
    fn piece_lists(&self) -> PathBuf {
        self.base.with_extension("fastresume")
    }

    fn new_folder(&self) -> PathBuf {
        self.base.join("new").join("Show")
    }

    fn old_folder(&self) -> PathBuf {
        self.base.join("old").join("Show")
    }

    /// Every file of the torrent, intact, in `dir`.
    fn place(&self, dir: &Path) {
        for (name, data) in &self.files {
            write(&dir.join(name), data);
        }
    }

    fn session(&self) -> PeerSession {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            fastresume_dir: Some(self.piece_lists()),
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        backend.set_web_seeds(self.web_seed);
        backend
    }

    fn engine(&self, backend: PeerSession) -> Engine<PeerSession> {
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        };
        Engine::new(backend, Store::open(self.base.join("store")).unwrap(), caps)
    }

    fn resume_path(&self) -> PathBuf {
        self.base
            .join("store/resumes")
            .join(format!("{}.json", self.hash))
    }

    /// A job saved as held, brought back through the normal restore.
    fn held(&self, held: Held) -> Mutex<Engine<PeerSession>> {
        let backend = self.session();
        backend.remember_source(
            &self.hash,
            Source::TorrentBytes {
                bytes: self.torrent.clone(),
            },
        );
        let mut engine = self.engine(backend);
        engine
            .add_with_options(
                self.hash.clone(),
                "Show".to_owned(),
                self.base.join("old").to_string_lossy().into_owned(),
                AddOptions {
                    paused: true,
                    only_files: held.selected.map(|s| s.into_iter().collect()),
                    layout: held.layout,
                    ..AddOptions::default()
                },
            )
            .unwrap();
        engine.save_all().unwrap();
        drop(engine);

        let mut resume: serde_json::Value =
            serde_json::from_slice(&std::fs::read(self.resume_path()).unwrap()).unwrap();
        resume["paused"] = true.into();
        resume["hold"] = serde_json::json!({"paused": held.paused, "forced": false});
        resume["progress"] = held.progress.unwrap_or_default().into();
        std::fs::write(self.resume_path(), serde_json::to_vec(&resume).unwrap()).unwrap();

        let mut engine = self.engine(self.session());
        engine.load_resumes().unwrap();
        Mutex::new(engine)
    }

    fn state(&self, engine: &Mutex<Engine<PeerSession>>) -> JobState {
        engine
            .lock()
            .unwrap()
            .jobs()
            .into_iter()
            .find(|j| j.id == self.hash)
            .unwrap()
            .state
    }

    fn settle(&self, engine: &Mutex<Engine<PeerSession>>) {
        wait_until("the check after reattaching", || {
            self.state(engine) != JobState::Checking
        });
    }

    /// Waits while ticking, like the app's worker thread.
    fn wait(&self, engine: &Mutex<Engine<PeerSession>>, what: &str, done: impl Fn() -> bool) {
        self.wait_by(1, engine, what, done);
    }

    fn wait_by(
        &self,
        secs: u64,
        engine: &Mutex<Engine<PeerSession>>,
        what: &str,
        done: impl Fn() -> bool,
    ) {
        let tick = || {
            engine.lock().unwrap().tick_elapsed(secs);
            done()
        };
        wait_or(what, tick, || format!("{:?}", view(self, engine)));
    }

    /// The torrent stops because of a kept file. That can take 600 seconds of
    /// ticks, too many to do one at a time on a slow machine.
    fn wait_stopped(&self, engine: &Mutex<Engine<PeerSession>>) {
        self.wait_by(10, engine, "the status", || {
            self.state(engine) == JobState::Error
        });
    }

    fn content_dir(&self, engine: &Mutex<Engine<PeerSession>>) -> PathBuf {
        engine.lock().unwrap().content_dir(&self.hash)
    }

    fn locate(&self, engine: &Mutex<Engine<PeerSession>>, dir: &Path) -> Result<String, String> {
        reattach(engine, &self.hash, Action::Locate(dir)).map_err(|e| e.message)
    }

    fn again(&self, engine: &Mutex<Engine<PeerSession>>) -> Result<String, String> {
        reattach(engine, &self.hash, Action::DownloadAgain).map_err(|e| e.message)
    }

    fn assert_still_held(&self, engine: &Mutex<Engine<PeerSession>>, resume: &[u8]) {
        assert!(matches!(
            self.state(engine),
            JobState::Missing | JobState::PartlyMissing
        ));
        assert_eq!(self.content_dir(engine), self.old_folder());
        assert!(std::fs::read(self.resume_path()).unwrap() == resume);
    }

    /// The action is turned down with `why`, and nothing anywhere changed.
    fn refused(&self, engine: &Mutex<Engine<PeerSession>>, action: Action, why: &str) {
        let resume = std::fs::read(self.resume_path()).unwrap();
        let before = snapshot(&self.base);
        let err = reattach(engine, &self.hash, action).expect_err(why).message;
        assert!(err.contains(why), "expected {why:?}, got {err:?}");
        assert!(snapshot(&self.base) == before, "{why}: something changed");
        self.assert_still_held(engine, &resume);
    }
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

#[test]
fn locate_takes_the_folder_or_the_folder_around_it_and_touches_nothing() {
    for pick_parent in [true, false] {
        let case = Case::new(three(), false);
        let found = case.base.join("new").join("Renamed");
        let found = if pick_parent {
            case.new_folder()
        } else {
            found
        };
        case.place(&found);
        let engine = case.held(case.complete());
        assert_eq!(case.state(&engine), JobState::Missing);
        let before = snapshot(&found);
        let chosen = if pick_parent {
            found.parent().unwrap().to_path_buf()
        } else {
            found.clone()
        };

        case.locate(&engine, &chosen).unwrap();
        case.settle(&engine);

        assert_eq!(case.content_dir(&engine), found);
        assert!(snapshot(&found) == before);
        assert!(!case.old_folder().exists());
        let resume = std::fs::read_to_string(case.resume_path()).unwrap();
        assert!(resume.contains("\"hold\": null"), "{resume}");
        assert!(matches!(
            case.state(&engine),
            JobState::Active | JobState::Done
        ));
    }
}

#[test]
fn a_paused_job_stays_paused_after_locate() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(Held {
        paused: true,
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
    case.settle(&engine);
    assert_eq!(case.state(&engine), JobState::Paused);
    let opened = engine.lock().unwrap().history_snapshot(&case.hash).unwrap();
    assert_eq!(opened.files.len(), 3, "opened at once");
}

#[test]
fn locate_refuses_missing_files_and_download_again_fetches_only_them() {
    let case = Case::new(three(), true);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("b.bin")).unwrap();
    let engine = case.held(case.complete());

    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "b.bin: not found",
    );

    let kept = snapshot(&case.old_folder());
    case.again(&engine).unwrap();
    let b = case.old_folder().join("b.bin");
    case.wait(&engine, "the missing file", || {
        std::fs::read(&b).is_ok_and(|d| d == case.files[1].1)
    });
    for (path, was) in &kept {
        assert!(
            &snapshot(&case.old_folder())[path] == was,
            "{}",
            path.display()
        );
    }
}

/// Only a.bin is ticked. Its last piece ends in b.bin, so that file is needed.
#[test]
fn an_unticked_file_is_not_created_until_something_is_written_to_it() {
    for again in [false, true] {
        let mut files = three();
        files.push(("sub/d.bin", content(20_000, 4)));
        files.push(("sub/empty.bin", Vec::new()));
        let case = Case::new(files, true);
        let engine = if again {
            let engine = case.held(Held {
                selected: Some(vec![0]),
                ..case.complete()
            });
            case.again(&engine).unwrap();
            engine
        } else {
            let mut engine = case.engine(case.session());
            let bytes = case.torrent.clone();
            engine
                .backend()
                .remember_source(&case.hash, Source::TorrentBytes { bytes });
            let options = AddOptions {
                only_files: Some([0].into()),
                layout: ContentLayout::Subfolder,
                ..AddOptions::default()
            };
            let save = case.base.join("old").to_string_lossy().into_owned();
            engine
                .add_with_options(case.hash.clone(), "Show".to_owned(), save, options)
                .unwrap();
            Mutex::new(engine)
        };
        let there = || {
            let files = snapshot(&case.old_folder()).into_keys();
            let name = |p: PathBuf| p.strip_prefix(case.old_folder()).unwrap().to_path_buf();
            files.map(name).collect::<Vec<_>>()
        };
        let done = |engine: &Mutex<Engine<PeerSession>>| {
            case.wait(engine, "done", || case.state(engine) == JobState::Done);
            assert_eq!(there(), [Path::new("a.bin"), Path::new("b.bin")]);
            assert!(!case.old_folder().join("sub").exists());
            let b = std::fs::read(case.old_folder().join("b.bin")).unwrap();
            assert!(b == case.files[1].1[..9_152], "the end of piece 2");
        };
        done(&engine);
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);
        let engine = reload(&case, |_| {});
        done(&engine);

        let all = (0..5).collect();
        engine
            .lock()
            .unwrap()
            .set_only_files(&case.hash, all)
            .unwrap();
        case.wait(&engine, "the other files", || {
            let whole = |(name, data): &(&str, Vec<u8>)| {
                std::fs::read(case.old_folder().join(name)).is_ok_and(|d| d == *data)
            };
            case.files.iter().all(whole)
        });
    }
}

/// The unticked files end exactly where the ticked one starts.
#[test]
fn unticked_files_that_end_before_a_ticked_one_are_never_created() {
    for again in [false, true] {
        let files = vec![
            ("sub/a.bin", content(16_384, 1)),
            ("none/empty.bin", Vec::new()),
            ("c.bin", content(20_000, 3)),
            ("empty.bin", Vec::new()),
        ];
        let case = Case::new(files, true);
        let only = vec![2, 3];
        let engine = if again {
            let selected = Some(only);
            let engine = case.held(Held {
                selected,
                ..case.complete()
            });
            case.again(&engine).unwrap();
            engine
        } else {
            let mut engine = case.engine(case.session());
            let bytes = case.torrent.clone();
            engine
                .backend()
                .remember_source(&case.hash, Source::TorrentBytes { bytes });
            let options = AddOptions {
                only_files: Some(only.into_iter().collect()),
                layout: ContentLayout::Subfolder,
                ..AddOptions::default()
            };
            let save = case.base.join("old").to_string_lossy().into_owned();
            engine
                .add_with_options(case.hash.clone(), "Show".to_owned(), save, options)
                .unwrap();
            Mutex::new(engine)
        };
        case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
        let at = |name: &str| case.old_folder().join(name);
        assert!(std::fs::read(at("c.bin")).unwrap() == case.files[2].1);
        assert_eq!(std::fs::metadata(at("empty.bin")).unwrap().len(), 0);
        assert!(!at("sub").exists() && !at("none").exists(), "{again}");
    }
}

#[test]
fn locate_names_files_that_are_still_in_the_old_folder() {
    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("c.bin")).unwrap();
    let engine = case.held(case.complete());
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "c.bin: not found (it is still in",
    );
}

#[test]
fn without_saved_progress_only_selected_files_must_be_there() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("c.bin")).unwrap();
    let engine = case.held(Held {
        progress: None,
        ..case.complete()
    });
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "c.bin: not found",
    );

    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("c.bin")).unwrap();
    let engine = case.held(Held {
        progress: None,
        selected: Some(vec![0, 1]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
}

#[test]
fn entries_that_are_not_a_readable_file_of_the_right_size_are_refused() {
    type Change = fn(&Case, &Path);
    let changes: [(&str, Change); 4] = [
        ("is or goes through a link", |case, file| {
            std::fs::create_dir_all(case.base.join("elsewhere")).unwrap();
            std::fs::remove_file(file).unwrap();
            link_dir(&case.base.join("elsewhere"), file);
        }),
        ("is a folder", |_, file| {
            std::fs::remove_file(file).unwrap();
            std::fs::create_dir(file).unwrap();
        }),
        ("is longer than expected", |_, file| {
            write(file, &content(40_001, 1));
        }),
        ("does not match the torrent", |_, file| {
            write(file, &content(40_000, 7));
        }),
    ];
    for (why, change) in changes {
        let case = Case::new(three(), false);
        case.place(&case.new_folder());
        change(&case, &case.new_folder().join("a.bin"));
        let engine = case.held(case.complete());
        case.refused(&engine, Action::Locate(&case.new_folder()), why);
    }

    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    let engine = case.held(case.complete());
    let locked = make_unreadable(&case.old_folder().join("b.bin"));
    let err = case.again(&engine).unwrap_err();
    assert!(err.contains("b.bin: cannot be read"), "{err}");
    drop(locked);
    case.again(&engine).unwrap();
}

#[test]
fn a_link_as_a_folder_inside_the_torrent_is_refused() {
    let files = vec![
        ("a.bin", content(40_000, 1)),
        ("sub/c.bin", content(20_000, 3)),
    ];
    let case = Case::new(files, false);
    case.place(&case.new_folder());
    std::fs::rename(case.new_folder().join("sub"), case.base.join("real-sub")).unwrap();
    link_dir(&case.base.join("real-sub"), &case.new_folder().join("sub"));
    let engine = case.held(case.complete());
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "is or goes through a link",
    );
}

#[test]
fn complete_files_that_are_now_empty_or_zeros_only_come_back_with_download_again() {
    // Pieces 2 and 4 are shared with the neighbours.
    for data in [Vec::new(), vec![0u8; 30_000]] {
        let case = Case::new(three(), true);
        case.place(&case.old_folder());
        write(&case.old_folder().join("b.bin"), &data);
        let engine = case.held(case.complete());
        case.refused(
            &engine,
            Action::Locate(&case.base.join("old")),
            "b.bin: does not match the torrent",
        );
        case.again(&engine).unwrap();
        let b = case.old_folder().join("b.bin");
        case.wait(&engine, "the file", || {
            std::fs::read(&b).is_ok_and(|d| d == case.files[1].1)
        });
    }
}

#[test]
fn a_truncated_complete_file_is_refused_by_both_actions() {
    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    write(&case.old_folder().join("c.bin"), &case.files[2].1[..19_000]);
    let engine = case.held(case.complete());
    case.refused(&engine, Action::DownloadAgain, "c.bin: does not match");
    case.refused(
        &engine,
        Action::Locate(&case.base.join("old")),
        "c.bin: does not match",
    );
}

#[test]
fn unfinished_files_of_this_torrent_are_continued() {
    // Short, empty and preallocated are all what a download leaves behind.
    let b = content(49_152, 2);
    for (data, saved) in [
        (b[..32_768].to_vec(), 32_768),
        (Vec::new(), 0),
        (vec![0u8; 49_152], 0),
    ] {
        let case = Case::new(aligned(), true);
        case.place(&case.new_folder());
        write(&case.new_folder().join("b.bin"), &data);
        let engine = case.held(Held {
            progress: Some(vec![32_768, saved, 16_384]),
            ..case.complete()
        });
        let kept = snapshot(&case.new_folder());
        case.locate(&engine, &case.new_folder()).unwrap();
        let path = case.new_folder().join("b.bin");
        case.wait(&engine, "the rest of the file", || {
            std::fs::read(&path).is_ok_and(|d| d == b)
        });
        for name in ["a.bin", "c.bin"] {
            let file = case.new_folder().join(name);
            assert!(snapshot(&case.new_folder())[&file] == kept[&file], "{name}");
        }
    }
}

#[test]
fn a_download_stopped_between_pieces_is_continued() {
    // Pieces 0, 1 and 5 had arrived; b was never written to.
    let case = Case::new(three(), true);
    let mut a = case.files[0].1.clone();
    a[32_768..].fill(0);
    let mut c = case.files[2].1.clone();
    c[..11_920].fill(0);
    write(&case.new_folder().join("a.bin"), &a);
    write(&case.new_folder().join("b.bin"), b"");
    write(&case.new_folder().join("c.bin"), &c);
    let engine = case.held(Held {
        progress: Some(vec![32_768, 0, 8_080]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
    case.wait(&engine, "all three files", || {
        case.files.iter().all(|(name, data)| {
            std::fs::read(case.new_folder().join(name)).is_ok_and(|d| d == *data)
        })
    });
}

#[test]
fn download_again_on_a_paused_job_waits_for_resume() {
    let case = Case::new(three(), true);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(Held {
        paused: true,
        ..case.complete()
    });
    case.again(&engine).unwrap();
    case.settle(&engine);
    for _ in 0..30 {
        engine.lock().unwrap().tick_elapsed(1);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let b = case.old_folder().join("b.bin");
    assert!(std::fs::read(&b).unwrap().iter().all(|x| *x == 0));
    assert_eq!(case.state(&engine), JobState::Paused);

    engine.lock().unwrap().resume(&case.hash).unwrap();
    case.wait(&engine, "the missing file", || {
        std::fs::read(&b).is_ok_and(|d| d == case.files[1].1)
    });
}

#[test]
fn a_partial_file_with_too_little_of_what_was_saved_is_refused() {
    let case = Case::new(vec![("big.bin", content(100_000, 4))], false);
    let mut data = content(100_000, 8);
    data[..16_384].copy_from_slice(&case.files[0].1[..16_384]);
    write(&case.new_folder().join("big.bin"), &data);
    let engine = case.held(Held {
        progress: Some(vec![90_000]),
        ..case.complete()
    });
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "big.bin: does not match",
    );
}

#[test]
fn a_declared_empty_file_is_kept() {
    let case = Case::new(
        vec![("a.bin", content(40_000, 1)), ("empty.bin", Vec::new())],
        false,
    );
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    let before = snapshot(&case.new_folder());
    case.locate(&engine, &case.new_folder()).unwrap();
    case.settle(&engine);
    assert!(snapshot(&case.new_folder()) == before);
}

#[test]
fn neighbours_that_stop_a_file_from_being_checked_are_named_as_the_reason() {
    let files = [
        ("a.bin", content(40_000, 1)),
        ("small.bin", content(100, 5)),
        ("b.bin", content(30_000, 2)),
    ];
    // Nothing in the torrent verifies, so nothing says this is its folder.
    let case = Case::new(files[1..].to_vec(), false);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(case.complete());
    case.refused(
        &engine,
        Action::DownloadAgain,
        "small.bin: cannot be checked because a neighbouring file is missing",
    );

    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    write(&case.old_folder().join("b.bin"), &case.files[1].1[..100]);
    let engine = case.held(case.complete());
    case.refused(
        &engine,
        Action::DownloadAgain,
        "a.bin: cannot be checked because a neighbouring file is missing or incomplete",
    );
}

#[test]
fn a_neighbour_with_other_content_still_refuses_the_file_next_to_it() {
    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    let mut b = content(30_000, 9);
    b[0] = 1;
    write(&case.old_folder().join("b.bin"), &b);
    let engine = case.held(case.complete());
    case.refused(
        &engine,
        Action::DownloadAgain,
        "a.bin: does not match the torrent",
    );
}

#[test]
fn a_folder_of_another_torrent_is_refused() {
    // Each entry: the other torrent's save folder (under `new`): equal and inside.
    for save in ["", "Show"] {
        let case = Case::new(three(), false);
        case.place(&case.new_folder());
        let engine = case.held(case.complete());
        add_other(
            &engine,
            &case.base.join("new").join(save),
            ContentLayout::Subfolder,
        );
        let name = if save.is_empty() { "Show" } else { "Other" };
        case.refused(
            &engine,
            Action::Locate(&case.new_folder()),
            &format!("that folder is also used by \"{name}\""),
        );
    }
    // Said before any file is looked at.
    let case = Case::new(three(), false);
    let engine = case.held(case.complete());
    add_other(&engine, &case.base.join("far"), ContentLayout::Subfolder);
    let theirs = case.base.join("far").join("Other");
    std::fs::create_dir_all(&theirs).unwrap();
    case.refused(&engine, Action::Locate(&theirs), "also used by");
}

#[test]
fn a_flat_torrent_claims_its_files_not_its_save_folder() {
    // A flat torrent sitting in the folder around: nothing of it is in `Show`.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    add_other(&engine, &case.base.join("new"), ContentLayout::NoSubfolder);
    case.locate(&engine, &case.new_folder()).unwrap();

    // One whose file lies inside the folder.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    add_other(&engine, &case.new_folder(), ContentLayout::NoSubfolder);
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "that folder is also used by \"Other\"",
    );
}

fn other(dir: &Path, flat: bool, files: Option<&[&str]>) -> OtherFolder {
    OtherFolder {
        id: "other".to_owned(),
        name: "Other".to_owned(),
        dir: dir.to_path_buf(),
        flat,
        files: files.map(|list| list.iter().map(|f| (*f).to_owned()).collect()),
    }
}

#[test]
fn the_folder_rule_between_own_and_flat_torrents() {
    let base = std::env::temp_dir().join("pt-folder-rule");
    let downloads = base.join("Downloads");
    let show = downloads.join("Show");
    let files = vec!["a.bin".to_owned(), "b.bin".to_owned()];
    // (mine flat, mine folder, theirs, refused)
    let cases = [
        // own and own: equal, inside, around, beside.
        (false, &show, other(&show, false, None), true),
        (false, &show, other(&show.join("x"), false, None), true),
        (false, &show, other(&downloads, false, None), true),
        (
            false,
            &show,
            other(&downloads.join("Else"), false, None),
            false,
        ),
        // theirs flat, mine own: only a file of theirs inside my folder.
        (
            false,
            &show,
            other(&downloads, true, Some(&["x.mkv"])),
            false,
        ),
        (false, &show, other(&show, true, Some(&["x.mkv"])), true),
        (
            false,
            &show,
            other(&downloads, true, Some(&["Show/x.mkv"])),
            true,
        ),
        // mine flat, theirs own: only a file of mine inside their folder.
        (true, &downloads, other(&show, false, None), false),
        (
            true,
            &downloads,
            other(&downloads.join("a.bin"), false, None),
            true,
        ),
        (true, &show, other(&show, false, None), true),
        // flat and flat: a common file.
        (
            true,
            &downloads,
            other(&downloads, true, Some(&["x.mkv"])),
            false,
        ),
        (
            true,
            &downloads,
            other(&downloads, true, Some(&["a.bin"])),
            true,
        ),
        // Unknown flat file list: their save folder and the target overlap.
        // (G8) overlap in either direction.
        (false, &show, other(&downloads, true, None), true),
        (false, &show, other(&show, true, None), true),
        (false, &show, other(&show.join("x"), true, None), true),
        (true, &downloads, other(&downloads, true, None), true),
        (true, &downloads, other(&show, true, None), true),
        (
            true,
            &show,
            other(&downloads.join("Else"), true, None),
            false,
        ),
    ];
    for (i, (flat, dir, theirs, refused)) in cases.into_iter().enumerate() {
        let others = [theirs];
        let found = folder_clash(dir, flat, &files, &others).is_some();
        assert_eq!(found, refused, "case {i}");
    }
}

#[test]
fn the_folder_rule_follows_the_platform_case_rules() {
    let base = std::env::temp_dir().join("pt-folder-case");
    let others = [other(&base.join("SHOW"), false, None)];
    let found = folder_clash(&base.join("show"), false, &[], &others).is_some();
    assert_eq!(found, cfg!(any(windows, target_os = "macos")));
}

#[test]
fn a_torrent_whose_folder_cannot_be_resolved_is_compared_by_its_text() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    // Never created, so it has no real path.
    add_other(
        &engine,
        &case.new_folder().join("not-there"),
        ContentLayout::Subfolder,
    );
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "that folder is also used by \"Other\"",
    );
}
/// A second, paused torrent saved at `save`. A subfolder one named "Show"
/// ends up exactly at `save/Show`.
fn add_other(engine: &Mutex<Engine<PeerSession>>, save: &Path, layout: ContentLayout) {
    let name = if save.ends_with("new") && layout == ContentLayout::Subfolder {
        "Show"
    } else {
        "Other"
    };
    add_job(
        engine,
        name,
        save,
        layout,
        vec![("other.bin", content(20_000, 6))],
    );
}

fn add_job(
    engine: &Mutex<Engine<PeerSession>>,
    name: &str,
    save: &Path,
    layout: ContentLayout,
    files: Files,
) {
    let other = Case::new(files, false);
    let mut engine = engine.lock().unwrap();
    engine.backend().remember_source(
        &other.hash,
        Source::TorrentBytes {
            bytes: other.torrent.clone(),
        },
    );
    engine
        .add_with_options(
            other.hash.clone(),
            name.to_owned(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                paused: true,
                layout,
                ..AddOptions::default()
            },
        )
        .unwrap();
}

#[test]
fn only_one_action_runs_at_a_time_and_only_on_a_held_job() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    let busy = engine.lock().unwrap().begin_action("another").unwrap();
    let err = case.locate(&engine, &case.new_folder()).unwrap_err();
    assert!(err.contains("still running"), "{err}");
    drop(busy);
    case.locate(&engine, &case.new_folder()).unwrap();
    let err = case.locate(&engine, &case.new_folder()).unwrap_err();
    assert!(err.contains("not missing any files"), "{err}");
}

#[test]
fn a_failed_save_after_the_open_keeps_the_hold_and_a_retry_works() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    let blocker = case.resume_path().with_extension("bak");
    let _ = std::fs::remove_file(&blocker);
    std::fs::create_dir(&blocker).unwrap();
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "could not save the new location",
    );
    std::fs::remove_dir(&blocker).unwrap();
    case.locate(&engine, &case.new_folder()).unwrap();
}

#[test]
fn a_failed_save_downloads_nothing_and_names_what_was_left() {
    let case = Case::new(three(), true);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(case.complete());
    let blocker = case.resume_path().with_extension("bak");
    let _ = std::fs::remove_file(&blocker);
    std::fs::create_dir(&blocker).unwrap();
    let resume = std::fs::read(case.resume_path()).unwrap();

    let err = case.again(&engine).unwrap_err();
    assert!(err.contains("could not save the new location"), "{err}");
    assert!(err.contains("empty files"), "{err}");
    assert!(!err.contains("nothing was changed"), "{err}");
    std::thread::sleep(std::time::Duration::from_millis(800));
    assert_eq!(
        std::fs::metadata(case.old_folder().join("b.bin"))
            .unwrap()
            .len(),
        0
    );
    case.assert_still_held(&engine, &resume);
}

#[test]
fn locate_needs_proof_for_every_file_it_requires() {
    // A file that had data must not be accepted as only zeros or empty.
    for data in [Vec::new(), vec![0u8; 30_000]] {
        let case = Case::new(three(), false);
        case.place(&case.new_folder());
        write(&case.new_folder().join("b.bin"), &data);
        let engine = case.held(Held {
            progress: Some(vec![40_000, 9_000, 20_000]),
            ..case.complete()
        });
        case.refused(&engine, Action::Locate(&case.new_folder()), "b.bin:");
    }

    // Progress that says nothing: every selected file is required.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("c.bin")).unwrap();
    let engine = case.held(Held {
        progress: Some(vec![0, 0, 0]),
        ..case.complete()
    });
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "c.bin: not found",
    );

    // A deselected file is never required, whatever was saved for it.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("c.bin")).unwrap();
    let engine = case.held(Held {
        selected: Some(vec![0, 1]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
}

#[test]
fn locate_picks_the_candidate_that_passes_the_check() {
    // Same names with other content at the top, the real files in `Show`.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let top = case.base.join("new");
    for (name, data) in &case.files {
        write(&top.join(name), &content(data.len(), 9));
    }
    let engine = case.held(case.complete());
    case.locate(&engine, &top).unwrap();
    assert_eq!(case.content_dir(&engine), case.new_folder());

    // Both pass: the folder that was chosen.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    case.place(&case.base.join("new"));
    let engine = case.held(case.complete());
    case.locate(&engine, &case.base.join("new")).unwrap();
    assert_eq!(case.content_dir(&engine), case.base.join("new"));
}

#[test]
fn the_result_says_which_bytes_could_not_be_checked() {
    let case = Case::new(three(), false);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(case.complete());
    let said = case.again(&engine).unwrap();
    // a has 7232 bytes in piece 2, c has 11920 in piece 4.
    assert!(
        said.contains("7232 bytes of a.bin could not be checked"),
        "{said}"
    );
    assert!(said.contains("11920 bytes of c.bin"), "{said}");
}

#[test]
fn a_job_added_or_moved_during_the_check_is_not_committed_over() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    let ctx = engine.lock().unwrap().reattach_begin(&case.hash).unwrap();
    // Added after the others' folders were looked at.
    add_other(&engine, &case.base.join("far"), ContentLayout::Subfolder);
    let target = case.new_folder();
    let checked = Checked {
        complete: false,
        output_dir: case.base.join("new").to_string_lossy().into_owned(),
        folder: "Show".to_owned(),
        layout: ContentLayout::Subfolder,
        root: target.clone(),
        root_id: None,
        plan: Vec::new(),
        files: Vec::new(),
        progress: Vec::new(),
        unchecked: Vec::new(),
        others: Vec::new(),
        claims: Vec::new(),
    };
    let err = engine.lock().unwrap().reattach_commit(&ctx, checked);
    let err = err.unwrap_err().to_string();
    assert!(err.contains("try again"), "{err}");
}

#[test]
fn a_job_removed_while_its_files_were_checked_is_not_opened() {
    let case = Case::new(three(), false);
    let engine = case.held(case.complete());
    let ctx = engine.lock().unwrap().reattach_begin(&case.hash).unwrap();
    engine.lock().unwrap().remove(&case.hash, false).unwrap();
    let target = case.new_folder();
    let checked = Checked {
        complete: false,
        output_dir: case.base.join("new").to_string_lossy().into_owned(),
        folder: "Show".to_owned(),
        layout: ContentLayout::Subfolder,
        root: target.clone(),
        root_id: None,
        plan: Vec::new(),
        files: Vec::new(),
        progress: Vec::new(),
        unchecked: Vec::new(),
        others: Vec::new(),
        claims: Vec::new(),
    };
    let err = engine.lock().unwrap().reattach_commit(&ctx, checked);
    assert!(err.unwrap_err().to_string().contains("changed while"));
    assert!(!target.exists());
}

#[test]
fn removing_a_located_torrent_keeps_the_other_files_in_its_folder() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    case.locate(&engine, &case.new_folder()).unwrap();
    case.settle(&engine);
    write(&case.new_folder().join("mine.txt"), b"keep me");
    engine.lock().unwrap().remove(&case.hash, true).unwrap();
    assert!(case.new_folder().join("mine.txt").exists());
    assert!(!case.new_folder().join("a.bin").exists());
}

#[test]
fn resume_and_force_start_on_a_held_torrent_say_why_nothing_happens() {
    // Not even the engine changes a held job that was paused.
    let paused = Case::new(three(), false);
    let held = paused.held(Held {
        paused: true,
        ..paused.complete()
    });
    {
        let mut engine = held.lock().unwrap();
        engine.resume(&paused.hash).unwrap();
        engine.save_all().unwrap();
    }
    let resume: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paused.resume_path()).unwrap()).unwrap();
    assert_eq!(resume["hold"]["paused"], true);

    let case = Case::new(three(), false);
    let engine = case.held(case.complete());
    let mut engine = engine.lock().unwrap();
    for result in [
        pixeltorrent::commands::resume_job(&mut engine, &case.hash),
        pixeltorrent::commands::force_start_job(&mut engine, &case.hash),
    ] {
        let message = result.unwrap_err().message;
        assert!(message.contains("Locate files"), "{message}");
    }
    assert!(matches!(engine.jobs()[0].state, JobState::Missing));
}

#[test]
fn set_location_is_refused_for_a_held_torrent() {
    let case = Case::new(three(), false);
    let engine = case.held(case.complete());
    case.place(&case.new_folder());
    let store = Store::open(case.base.join("store")).unwrap();
    let before = snapshot(&case.base);
    let target = case.base.join("new").to_string_lossy().into_owned();
    for mode in [LocationMode::AlreadyThere, LocationMode::Move] {
        let err = set_location(&engine, &store, &case.hash, &target, mode).unwrap_err();
        assert!(err.message.contains("Locate files"), "{}", err.message);
    }
    assert!(snapshot(&case.base) == before);
    assert_eq!(case.content_dir(&engine), case.old_folder());
}

#[test]
fn files_that_change_while_they_are_checked_are_refused() {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, SystemTime};

    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let file = std::fs::File::options()
        .write(true)
        .open(case.new_folder().join("c.bin"))
        .unwrap();
    let started = AtomicBool::new(false);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                n += 1;
                file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n))
                    .unwrap();
                started.store(true, Ordering::SeqCst);
            }
        });
        wait_until("the first change", || started.load(Ordering::SeqCst));
        let result = pixeltorrent::reattach::classify(
            &case.torrent,
            &case.new_folder(),
            None,
            &[],
            Action::DownloadAgain,
            &case.old_folder(),
        );
        stop.store(true, Ordering::SeqCst);
        let err = result.err().expect("refused");
        assert!(err.contains("changed while"), "{err}");
    });
}

#[test]
fn the_commit_looks_at_the_other_torrents_again() {
    let case = Case::new(three(), false);
    let engine = case.held(case.complete());
    add_other(&engine, &case.base.join("far"), ContentLayout::Subfolder);
    let ctx = engine.lock().unwrap().reattach_begin(&case.hash).unwrap();
    let other = engine.lock().unwrap().other_folders(&case.hash).remove(0);
    let commit = |root: PathBuf, seen: OtherFolder| {
        let checked = Checked {
            complete: false,
            output_dir: case.base.join("new").to_string_lossy().into_owned(),
            folder: "Show".to_owned(),
            layout: ContentLayout::Subfolder,
            root,
            root_id: None,
            plan: Vec::new(),
            files: Vec::new(),
            progress: Vec::new(),
            unchecked: Vec::new(),
            others: vec![seen],
            claims: vec![other.clone()],
        };
        let result = engine.lock().unwrap().reattach_commit(&ctx, checked);
        result.unwrap_err().to_string()
    };
    // It moved since its folder was looked at.
    let before = OtherFolder {
        dir: case.base.join("before"),
        ..other.clone()
    };
    let err = commit(case.new_folder(), before);
    assert!(err.contains("try again"), "{err}");
    // It did not, and the target is its folder.
    let err = commit(other.dir.clone(), other.clone());
    assert!(err.contains("also used by"), "{err}");
}

/// Rewrite the saved resume and load it in a fresh engine.
fn reload(case: &Case, change: impl Fn(&mut serde_json::Value)) -> Mutex<Engine<PeerSession>> {
    let mut resume: serde_json::Value =
        serde_json::from_slice(&std::fs::read(case.resume_path()).unwrap()).unwrap();
    change(&mut resume);
    std::fs::write(case.resume_path(), serde_json::to_vec(&resume).unwrap()).unwrap();
    let mut engine = case.engine(case.session());
    engine.load_resumes().unwrap();
    Mutex::new(engine)
}

/// A job saved as one that completed and was then paused.
fn completed(resume: &mut serde_json::Value) {
    resume["completed_at"] = 1.into();
    resume["finished"] = true.into();
}

fn view(case: &Case, engine: &Mutex<Engine<PeerSession>>) -> Job {
    let jobs = engine.lock().unwrap().jobs();
    jobs.into_iter().find(|j| j.id == case.hash).unwrap()
}

#[test]
fn a_held_torrent_that_had_finished_is_not_started_or_called_finished() {
    let case = Case::new(three(), false);
    drop(case.held(Held {
        paused: true,
        ..case.complete()
    }));
    let engine = reload(&case, completed);
    let before = snapshot(&case.base.join("old"));
    {
        let mut engine = engine.lock().unwrap();
        assert!(resume_job(&mut engine, &case.hash).is_err());
        engine.resume(&case.hash).unwrap();
        engine.force_start(&case.hash).unwrap();
        toggle_pause_all(&mut engine).unwrap();
        for _ in 0..3 {
            engine.tick_elapsed(1);
        }
        engine.save_all().unwrap();
    }
    let job = view(&case, &engine);
    assert_eq!(job.state, JobState::Missing);
    assert!(!job.is_finished());
    assert_eq!((job.size_bytes, job.progress), (90_000, 0.0));
    assert!(snapshot(&case.base.join("old")) == before);
    let resume: serde_json::Value =
        serde_json::from_slice(&std::fs::read(case.resume_path()).unwrap()).unwrap();
    assert_eq!(resume["hold"]["paused"], true);
    assert_eq!(resume["finished"], true, "{resume}");
}

#[test]
fn a_paused_torrent_shows_its_size_and_progress_after_a_restart() {
    // Finished, half done, and finished as an older version saved it.
    for (there, old, percent) in [(3, false, 100.0), (1, false, 100.0 / 3.0), (3, true, 100.0)] {
        let case = Case::new(aligned(), false);
        for (name, data) in &case.files[..there] {
            write(&case.old_folder().join(name), data);
        }
        drop(case.held(case.complete()));
        let engine = reload(&case, |resume| {
            resume.as_object_mut().unwrap().remove("hold");
            let mut progress = case.full();
            progress[there..].fill(0);
            resume["progress"] = progress.into();
            if there == 3 {
                completed(resume);
            }
            if old {
                resume.as_object_mut().unwrap().remove("finished");
            }
        });
        case.wait(&engine, "the file check", || {
            view(&case, &engine).state != JobState::Checking
        });
        let job = view(&case, &engine);
        assert_eq!(job.state, JobState::Paused);
        assert_eq!(job.size_bytes, 98_304);
        assert!((job.progress - percent).abs() < 0.1, "{}", job.progress);
        assert_eq!(job.is_finished(), there == 3);
    }
}

#[test]
fn a_paused_finished_torrent_downloading_missing_files_again_is_not_seeding() {
    let case = Case::new(aligned(), false);
    write(&case.old_folder().join("a.bin"), &case.files[0].1);
    drop(case.held(Held {
        paused: true,
        ..case.complete()
    }));
    let engine = reload(&case, completed);
    case.again(&engine).unwrap();
    engine.lock().unwrap().resume(&case.hash).unwrap();
    case.wait(&engine, "the check", || {
        view(&case, &engine).state != JobState::Checking
    });
    for _ in 0..5 {
        engine.lock().unwrap().tick_elapsed(1);
    }
    let job = view(&case, &engine);
    assert_eq!(job.state, JobState::Active, "{job:?}");
}

#[test]
fn resuming_a_finished_torrent_before_its_files_were_looked_at_opens_nothing() {
    for force in [false, true] {
        let case = Case::new(three(), false);
        drop(case.held(case.complete()));
        let release = Arc::new(AtomicBool::new(false));
        let mut resume: serde_json::Value =
            serde_json::from_slice(&std::fs::read(case.resume_path()).unwrap()).unwrap();
        resume.as_object_mut().unwrap().remove("hold");
        completed(&mut resume);
        std::fs::write(case.resume_path(), serde_json::to_vec(&resume).unwrap()).unwrap();
        let mut engine = case.engine(case.session());
        let wait = release.clone();
        engine.set_check_probe(Arc::new(move |_| {
            while !wait.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }));
        engine.load_resumes().unwrap();
        if force {
            engine.force_start(&case.hash).unwrap();
        } else {
            engine.resume(&case.hash).unwrap();
        }
        let engine = Mutex::new(engine);
        assert_eq!(case.state(&engine), JobState::Checking);
        assert!(!case.old_folder().exists());
        release.store(true, Ordering::SeqCst);
        case.wait(&engine, "the file check", || {
            case.state(&engine) != JobState::Checking
        });
        assert_eq!(case.state(&engine), JobState::Missing);
        assert!(!case.old_folder().exists());
    }
}

/// The place that was checked is what is saved, not the link that led there.
#[test]
fn a_link_to_the_folder_is_saved_as_the_folder_itself() {
    for again in [false, true] {
        let case = Case::new(three(), true);
        let real = case.base.join("real").join("Files");
        case.place(&real);
        let link = if again {
            std::fs::remove_file(real.join("b.bin")).unwrap();
            case.old_folder()
        } else {
            case.new_folder()
        };
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        link_dir(&real, &link);
        let engine = case.held(case.complete());
        if again {
            case.again(&engine).unwrap();
        } else {
            case.locate(&engine, link.parent().unwrap()).unwrap();
        }
        assert_eq!(case.content_dir(&engine), real);
        case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);

        // The link now leads to files of the user's.
        let mine = case.base.join("mine");
        for (name, data) in &case.files {
            write(&mine.join(name), &content(data.len(), 9));
        }
        let before = snapshot(&mine);
        unlink_dir(&link);
        link_dir(&mine, &link);
        let engine = reload(&case, |_| {});
        case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
        assert_eq!(case.content_dir(&engine), real);
        assert!(snapshot(&mine) == before);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_folder_whose_name_cannot_be_saved_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let case = Case::new(three(), false);
    let odd = std::ffi::OsStr::from_bytes(b"odd\xff");
    let found = case.base.join("new").join(odd);
    case.place(&found);
    let engine = case.held(case.complete());
    case.refused(&engine, Action::Locate(&found), "cannot be saved");
}

/// Another torrent whose own folder holds a link into the folder chosen here.
#[test]
fn a_torrent_that_reaches_the_folder_through_a_link_is_refused() {
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(case.complete());
    let theirs = case.base.join("far").join("Other").join("sub");
    let files = vec![("sub/x.bin", content(20_000, 6))];
    add_job(
        &engine,
        "Other",
        &case.base.join("far"),
        ContentLayout::Subfolder,
        files,
    );
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    link_dir(&case.new_folder(), &theirs);
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "that folder is also used by \"Other\"",
    );

    // Where a link led is not known once its target is gone.
    let gone = case.base.join("gone");
    std::fs::create_dir(&gone).unwrap();
    unlink_dir(&theirs);
    link_dir(&gone, &theirs);
    std::fs::remove_dir(&gone).unwrap();
    case.refused(
        &engine,
        Action::Locate(&case.new_folder()),
        "\"Other\" cannot be found",
    );

    // It led elsewhere when the folder was checked, and here afterwards.
    std::fs::create_dir(&gone).unwrap();
    let ctx = engine.lock().unwrap().reattach_begin(&case.hash).unwrap();
    let found = case.new_folder();
    let checked = check_folder(&ctx.placement, &ctx.others, Action::Locate(&found)).unwrap();
    checked.recheck_others().unwrap();
    unlink_dir(&theirs);
    link_dir(&found, &theirs);
    let err = checked.recheck_others().unwrap_err();
    assert!(err.contains("try again"), "{err}");
}

/// 16 KiB pieces: notes.txt lies in the last piece of b.bin, next to c.bin.
fn with_notes() -> Files {
    vec![
        ("a.bin", content(40_000, 1)),
        ("b.bin", content(30_000, 2)),
        ("notes.txt", content(900, 5)),
        ("c.bin", content(20_000, 3)),
    ]
}

fn saved(case: &Case) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(case.resume_path()).unwrap()).unwrap()
}

#[test]
fn a_small_file_beside_the_missing_one_is_kept_and_the_download_completes() {
    let case = Case::new(with_notes(), true);
    case.place(&case.old_folder());
    let b = case.old_folder().join("b.bin");
    std::fs::remove_file(&b).unwrap();
    let kept = snapshot(&case.old_folder());
    let engine = case.held(case.complete());

    let said = case.again(&engine).unwrap();
    assert!(said.contains("900 bytes of notes.txt"), "{said}");
    assert!(saved(&case)["protected"].is_array());
    case.wait(&engine, "done", || case.state(&engine) == JobState::Done);

    assert!(std::fs::read(&b).unwrap() == case.files[1].1);
    let now = snapshot(&case.old_folder());
    assert!(kept.iter().all(|(path, was)| now[path] == *was));
    // Verified by now, so the next start is a normal one.
    assert!(saved(&case)["protected"].is_null());

    // The same with Locate, for a file that was never downloaded.
    let case = Case::new(with_notes(), true);
    case.place(&case.new_folder());
    std::fs::remove_file(case.new_folder().join("b.bin")).unwrap();
    let kept = snapshot(&case.new_folder());
    let engine = case.held(Held {
        progress: Some(vec![40_000, 0, 900, 20_000]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
    case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
    let now = snapshot(&case.new_folder());
    assert!(kept.iter().all(|(path, was)| now[path] == *was));
}

/// The bytes the missing file shares a piece with are the user's own. They are
/// kept through the download, a restart, a second look and Force recheck.
#[test]
fn a_kept_file_with_other_bytes_is_never_changed_and_is_named() {
    for (files, name, start, verified) in [
        (three(), "a.bin", 32_768, "c.bin"),
        (with_notes(), "notes.txt", 0, "a.bin"),
    ] {
        let case = Case::new(files, true);
        case.place(&case.old_folder());
        let mine = case.old_folder().join(name);
        let mut bytes = std::fs::read(&mine).unwrap();
        bytes[start..].fill(b'x');
        std::fs::write(&mine, &bytes).unwrap();
        let b = case.old_folder().join("b.bin");
        std::fs::remove_file(&b).unwrap();
        let print = || snapshot(&case.old_folder()).remove(&mine).unwrap();
        let before = print();
        let named = |engine: &Mutex<Engine<PeerSession>>| {
            case.wait_stopped(engine);
            let job = view(&case, engine);
            assert!(job.error.as_ref().unwrap().contains(name), "{job:?}");
            assert!(!job.is_finished() && job.progress < 100.0, "{job:?}");
            assert!(print() == before, "{name}");
        };

        let engine = case.held(case.complete());
        case.again(&engine).unwrap();
        named(&engine);
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);

        let engine = reload(&case, |_| {});
        named(&engine);
        {
            let mut engine = engine.lock().unwrap();
            pixeltorrent::commands::recheck_job(&mut engine, &case.hash).unwrap();
        }
        named(&engine);
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);

        // Its saved progress is partial now; that must not make it writable.
        std::fs::remove_file(&b).unwrap();
        std::fs::remove_file(case.old_folder().join("c.bin")).unwrap();
        let engine = reload(&case, |_| {});
        engine.lock().unwrap().resume(&case.hash).unwrap();
        case.wait(&engine, "missing", || {
            case.state(&engine) == JobState::PartlyMissing
        });
        case.again(&engine).unwrap();
        named(&engine);

        let mut engine = engine.into_inner().unwrap();
        let note = engine.remove(&case.hash, true).unwrap().expect("a note");
        assert!(note.contains("kept"), "{note}");
        assert!(std::fs::read(&mine).unwrap() == bytes);
        assert!(!b.exists());
        assert!(!case.old_folder().join(verified).exists());
    }
}

/// The way out that the status names.
#[test]
fn a_kept_file_that_was_moved_away_is_downloaded() {
    let case = Case::new(with_notes(), true);
    case.place(&case.old_folder());
    let notes = case.old_folder().join("notes.txt");
    std::fs::write(&notes, [b'x'; 900]).unwrap();
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(case.complete());
    case.again(&engine).unwrap();
    case.wait_stopped(&engine);
    std::fs::rename(&notes, case.base.join("mine.txt")).unwrap();
    pixeltorrent::commands::recheck_job(&mut engine.lock().unwrap(), &case.hash).unwrap_err();
    assert_eq!(case.state(&engine), JobState::PartlyMissing);
    assert!(!notes.exists());
    case.again(&engine).unwrap();
    case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
    assert!(std::fs::read(&notes).unwrap() == case.files[2].1);
    assert_eq!(
        std::fs::read(case.base.join("mine.txt")).unwrap(),
        [b'x'; 900]
    );
}

/// Ticks until the torrent is done, with a move and a command set for finished
/// downloads. Returns the notes, the notices and whether the command ran.
fn finish(case: &Case, engine: &Mutex<Engine<PeerSession>>) -> (Vec<String>, usize, bool) {
    let store = Store::open(case.base.join("store")).unwrap();
    let ran = case.base.join("ran.txt");
    let auto = Automation {
        move_enabled: true,
        move_dir: case.base.join("moved").to_string_lossy().into_owned(),
        script_enabled: true,
        script_cmd: format!("echo 1 >> \"{}\"", ran.display()),
        ..Automation::default()
    };
    let prefs = QuietPrefs {
        notify_complete: true,
        ..QuietPrefs::default()
    };
    let mut tracker = NoticeTracker::default();
    let mut notices = 0;
    let mut notes = Vec::new();
    let mut calm = 0;
    wait_until("done", || {
        engine.lock().unwrap().tick_elapsed(1);
        notes.extend(handle_completions(engine, &store, &auto));
        let jobs = engine.lock().unwrap().jobs();
        notices += tracker.observe(&jobs, &prefs, &|_| Vec::new()).len();
        calm += usize::from(jobs[0].state == JobState::Done);
        calm > 5
    });
    // The command runs on its own.
    std::thread::sleep(std::time::Duration::from_millis(500));
    (notes, notices, ran.exists())
}

fn import(case: &Case, paused: bool) -> Mutex<Engine<PeerSession>> {
    let backend = case.session();
    let bytes = case.torrent.clone();
    backend.remember_source(&case.hash, Source::TorrentBytes { bytes });
    let mut engine = case.engine(backend);
    let save = case.base.join("old").to_string_lossy().into_owned();
    let (hash, folder) = (case.hash.clone(), Some("Show".to_owned()));
    engine
        .add_import(hash, "Show".to_owned(), save, folder, true, paused)
        .unwrap();
    engine.save_all().unwrap();
    Mutex::new(engine)
}

#[test]
fn a_torrent_that_was_complete_when_it_came_does_not_count_as_finished_here() {
    let nothing = (Vec::new(), 0, false);
    // Imported, also paused and started after a restart.
    for paused in [false, true] {
        let case = Case::new(three(), false);
        case.place(&case.old_folder());
        let before = snapshot(&case.old_folder());
        let mut engine = import(&case, paused);
        if paused {
            engine.lock().unwrap().tick_elapsed(1);
            engine.lock().unwrap().save_all().unwrap();
            drop(engine);
            engine = reload(&case, |_| {});
            engine.lock().unwrap().resume(&case.hash).unwrap();
        }
        assert_eq!(finish(&case, &engine), nothing, "paused: {paused}");
        assert_eq!(case.content_dir(&engine), case.old_folder());
        // Opening an import touches the time of its files, not their bytes.
        let now = snapshot(&case.old_folder());
        assert_eq!(before.len(), now.len());
        assert!(before.iter().all(|(path, was)| now[path].1 == was.1));

        // Nor after the next start.
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);
        assert_eq!(finish(&case, &reload(&case, |_| {})), nothing);
    }

    // Located: this app had only a part of it.
    let case = Case::new(three(), false);
    case.place(&case.new_folder());
    let engine = case.held(Held {
        progress: Some(vec![40_000, 0, 0]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
    assert_eq!(finish(&case, &engine), nothing);
    assert_eq!(case.content_dir(&engine), case.new_folder());
}

#[test]
fn an_unfinished_import_counts_as_finished_once_it_is() {
    let case = Case::new(three(), true);
    case.place(&case.old_folder());
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = import(&case, false);
    let (notes, notices, ran) = finish(&case, &engine);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("moved"), "{notes:?}");
    assert!(notices > 0 && ran);
    let lines = std::fs::read_to_string(case.base.join("ran.txt")).unwrap();
    assert_eq!(lines.lines().count(), 1);
    assert_eq!(
        case.content_dir(&engine),
        case.base.join("moved").join("Show")
    );
}

/// The folder, a kept file or an unticked kept file is away when Force recheck
/// opens the torrent. Nothing is made in its place, and once it is back it is
/// still protected.
#[test]
fn a_kept_file_that_is_away_for_a_while_stays_protected() {
    for (away, selected) in [
        ("", None),
        ("notes.txt", None),
        ("notes.txt", Some(vec![0, 1, 3])),
    ] {
        let case = Case::new(with_notes(), true);
        case.place(&case.old_folder());
        let notes = case.old_folder().join("notes.txt");
        std::fs::write(&notes, [b'x'; 900]).unwrap();
        std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
        let engine = case.held(Held {
            selected: selected.clone(),
            ..case.complete()
        });
        case.again(&engine).unwrap();
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);
        let protected = saved(&case)["protected"].clone();
        assert!(protected.to_string().contains("[2,900]"), "{protected}");

        let engine = reload(&case, |resume| resume["paused"] = true.into());
        case.wait(&engine, "looked at", || {
            engine.lock().unwrap().ensure_not_held(&case.hash).is_ok()
        });
        let place = case.old_folder().join(away);
        let aside = case.base.join("aside");
        std::fs::rename(&place, &aside).unwrap();
        pixeltorrent::commands::recheck_job(&mut engine.lock().unwrap(), &case.hash).unwrap_err();
        for _ in 0..70 {
            engine.lock().unwrap().tick_elapsed(1);
            let state = case.state(&engine);
            let held = matches!(state, JobState::Missing | JobState::PartlyMissing);
            assert!(held, "{away} {state:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!place.exists());
        assert_eq!(saved(&case)["protected"], protected);
        assert_eq!(saved(&case)["hold"]["paused"], true);

        std::fs::rename(&aside, &place).unwrap();
        case.wait(&engine, "back", || case.state(&engine) == JobState::Paused);
        engine.lock().unwrap().resume(&case.hash).unwrap();
        case.wait_stopped(&engine);
        assert_eq!(std::fs::read(&notes).unwrap(), [b'x'; 900]);
    }
}

#[test]
fn a_moved_torrent_does_not_look_for_the_unticked_file_left_behind() {
    let case = Case::new(with_notes(), true);
    case.place(&case.new_folder());
    let notes = case.new_folder().join("notes.txt");
    let engine = case.held(Held {
        paused: true,
        selected: Some(vec![0, 1, 3]),
        ..case.complete()
    });
    case.locate(&engine, &case.new_folder()).unwrap();
    assert!(saved(&case)["protected"].to_string().contains("[2,900]"));
    let store = Store::open(case.base.join("store")).unwrap();
    let to = case.base.join("moved").to_string_lossy().into_owned();
    set_location(&engine, &store, &case.hash, &to, LocationMode::Move).unwrap();
    assert!(!saved(&case)["protected"].to_string().contains("[2,900]"));
    engine.lock().unwrap().resume(&case.hash).unwrap();
    case.wait(&engine, "done", || {
        let state = case.state(&engine);
        assert_ne!(state, JobState::PartlyMissing);
        state == JobState::Done
    });
    assert!(std::fs::read(&notes).unwrap() == case.files[2].1);
}

/// notes.txt is unticked and kept; b.bin is missing, and the only piece it is
/// in has notes.txt in it too.
fn unticked_notes(notes: &[u8]) -> (Case, Mutex<Engine<PeerSession>>, PathBuf) {
    let mut files = with_notes();
    files[0].1 = content(65_536, 1);
    files[1].1 = content(5_000, 2);
    let case = Case::new(files, true);
    case.place(&case.old_folder());
    let path = case.old_folder().join("notes.txt");
    std::fs::write(&path, notes).unwrap();
    std::fs::remove_file(case.old_folder().join("b.bin")).unwrap();
    let engine = case.held(Held {
        selected: Some(vec![0, 1, 3]),
        ..case.complete()
    });
    case.again(&engine).unwrap();
    (case, engine, path)
}

#[test]
fn an_unticked_kept_file_that_was_moved_away_ends_the_error() {
    let (case, engine, notes) = unticked_notes(&[b'x'; 900]);
    case.wait_stopped(&engine);
    let aside = case.base.join("mine.txt");
    std::fs::rename(&notes, &aside).unwrap();
    pixeltorrent::commands::recheck_job(&mut engine.lock().unwrap(), &case.hash).unwrap_err();
    assert_eq!(case.state(&engine), JobState::PartlyMissing);
    case.again(&engine).unwrap();
    case.wait(&engine, "done", || case.state(&engine) == JobState::Done);
    assert_eq!(std::fs::read(&aside).unwrap(), [b'x'; 900]);
}

/// The user edits an unticked kept file while the app is closed.
#[test]
fn an_unticked_kept_file_may_change_its_length() {
    let right = with_notes()[2].1.clone();
    let longer = [&right[..], b"more"].concat();
    for (edited, end, kept) in [
        (b"short".to_vec(), JobState::Error, "[2,900]"),
        (longer, JobState::Done, "[2,904]"),
    ] {
        let (case, engine, notes) = unticked_notes(&right);
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);
        std::fs::write(&notes, &edited).unwrap();
        let engine = reload(&case, |_| {});
        case.wait(&engine, "the end", || {
            let state = case.state(&engine);
            assert_ne!(state, JobState::PartlyMissing);
            state == end
        });
        engine.lock().unwrap().tick_elapsed(1);
        assert!(saved(&case)["protected"].to_string().contains(kept));
        let note = engine.lock().unwrap().remove(&case.hash, true).unwrap();
        assert!(note.expect("a note").contains("kept"));
        assert_eq!(std::fs::read(&notes).unwrap(), edited);
    }
}

#[test]
fn a_kept_file_that_grew_is_hashed_again_only_when_it_changes() {
    let right = with_notes()[2].1.clone();
    let (case, mut engine, notes) = unticked_notes(&right);
    let list = case.piece_lists().join(format!("{}.bitv", case.hash));
    let written = || std::fs::metadata(&list).unwrap().modified().unwrap();
    let mut restart = |edited: Option<&[u8]>, end: JobState| {
        engine.lock().unwrap().save_all().unwrap();
        *engine.lock().unwrap() = case.engine(case.session());
        // Its writer thread may still be at work.
        std::thread::sleep(std::time::Duration::from_millis(300));
        if let Some(edited) = edited {
            std::fs::write(&notes, edited).unwrap();
        }
        engine = reload(&case, |_| {});
        case.wait(&engine, "the end", || case.state(&engine) == end);
        engine.lock().unwrap().tick_elapsed(1);
    };
    let grown = [&right[..], b"more"].concat();
    restart(Some(&grown), JobState::Done);
    // b.bin was finished only now, so it is looked at in full once more.
    restart(None, JobState::Done);
    let first = written();
    for _ in 0..2 {
        restart(None, JobState::Done);
        assert_eq!(written(), first, "not hashed from the start again");
        assert!(saved(&case)["protected"].to_string().contains("[2,904]"));
    }
    // Back at its length with other bytes: the old piece list must not vouch.
    restart(Some(&[b'x'; 900]), JobState::Error);
    assert_ne!(written(), first);
    assert!(saved(&case)["protected"].to_string().contains("[2,900]"));
    assert_eq!(std::fs::read(&notes).unwrap(), [b'x'; 900]);
}

/// A kept file that never matches must not hide what happens to the others.
#[test]
fn a_ticked_file_edited_while_the_app_was_closed_is_not_called_complete() {
    let right = with_notes()[2].1.clone();
    let (case, mut engine, notes) = unticked_notes(&right);
    let list = case.piece_lists().join(format!("{}.bitv", case.hash));
    let written = || std::fs::metadata(&list).unwrap().modified().unwrap();
    let a = case.old_folder().join("a.bin");
    let mut restart = |edit: &dyn Fn()| {
        engine.lock().unwrap().save_all().unwrap();
        *engine.lock().unwrap() = case.engine(case.session());
        std::thread::sleep(std::time::Duration::from_millis(300));
        edit();
        engine = reload(&case, |_| {});
        case.wait(&engine, "the end", || case.state(&engine) == JobState::Done);
        engine.lock().unwrap().tick_elapsed(1);
    };
    restart(&|| std::fs::write(&notes, [&right[..], b"more"].concat()).unwrap());
    restart(&|| {});
    let first = written();
    restart(&|| {});
    assert_eq!(written(), first, "not hashed from the start again");
    // Not in the piece that is looked at in every file.
    let mut data = case.files[0].1.clone();
    data[40_000] ^= 1;
    restart(&|| std::fs::write(&a, &data).unwrap());
    assert!(std::fs::read(&a).unwrap() == case.files[0].1, "repaired");
}

/// Half of b.bin matches, and the rest is not zeros.
#[test]
fn an_unfinished_file_in_another_folder_is_not_continued() {
    let mut data = content(49_152, 2);
    data[32_768..].fill(b'x');
    for moved in [true, false] {
        let case = Case::new(aligned(), true);
        let folder = if moved {
            case.new_folder()
        } else {
            case.old_folder()
        };
        case.place(&folder);
        std::fs::remove_file(folder.join("c.bin")).unwrap();
        let b = folder.join("b.bin");
        write(&b, &data);
        let engine = case.held(Held {
            progress: Some(vec![32_768, 32_768, 0]),
            ..case.complete()
        });
        if moved {
            case.refused(&engine, Action::Locate(&folder), "b.bin: is unfinished");
            assert!(std::fs::read(&b).unwrap() == data);
            continue;
        }
        // Its own folder: continued as before.
        case.locate(&engine, &folder).unwrap();
        case.wait(&engine, "the rest of the file", || {
            std::fs::read(&b).is_ok_and(|d| d == case.files[1].1)
        });
    }
}

/// The limit is one for the whole process.
static LOOKUP_LIMIT: Mutex<()> = Mutex::new(());

/// A drive that does not answer must not hold Locate for ever, and must not
/// let it accept a folder it could not compare.
#[test]
fn a_drive_that_does_not_answer_refuses_locate_by_name_after_the_limit() {
    use pixeltorrent::engine::Placement;
    let files = three();
    let (torrent, _) = disk::torrent_in_order(&files, None);
    let base = std::env::temp_dir().join(format!("pt-silent-{}", std::process::id()));
    let chosen = base.join("chosen").join("Show");
    for (name, data) in &files {
        write(&chosen.join(name), data);
    }
    let silent = base.join("offline");
    let placement = Placement {
        torrent,
        output_dir: base.join("old").to_string_lossy().into_owned(),
        folder: "Show".to_owned(),
        layout: ContentLayout::Subfolder,
        selected: None,
        progress: Vec::new(),
    };
    let offline = other(&silent.join("Other"), false, None);
    let offline = OtherFolder {
        name: "Offline".to_owned(),
        ..offline
    };
    let _limit = LOOKUP_LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    silence_drive_for_test(silent.clone());
    set_lookup_limit_for_test(std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    let result = check_folder(&placement, &[offline], Action::Locate(&chosen));
    wake_drive_for_test(&silent);
    set_lookup_limit_for_test(std::time::Duration::ZERO);
    let Err(err) = result else {
        panic!("an unreachable folder cannot be compared");
    };
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{err}"
    );
    assert!(err.contains("\"Offline\""), "{err}");
    assert!(err.contains("does not answer"), "{err}");
}

/// A slow drive with many torrents takes longer than the limit in all, but it
/// does answer. One that never does is still refused, by its own name.
#[test]
fn a_slow_drive_that_keeps_answering_does_not_refuse_locate() {
    use pixeltorrent::engine::Placement;
    use std::time::{Duration, Instant};
    let files = three();
    let (torrent, _) = disk::torrent_in_order(&files, None);
    let base = std::env::temp_dir().join(format!("pt-slow-{}", std::process::id()));
    let chosen = base.join("chosen").join("Show");
    for (name, data) in &files {
        write(&chosen.join(name), data);
    }
    let placement = Placement {
        torrent,
        output_dir: base.join("old").to_string_lossy().into_owned(),
        folder: "Show".to_owned(),
        layout: ContentLayout::Subfolder,
        selected: None,
        progress: Vec::new(),
    };
    let named = |name: &str| OtherFolder {
        name: name.to_owned(),
        ..other(&base.join(name).join("Other"), false, None)
    };
    // More than there are threads, so some wait for their turn.
    let slow: Vec<_> = (0..12).map(|i| named(&format!("slow{i}"))).collect();
    let mut one_dead = slow.clone();
    one_dead.insert(3, named("dead"));

    let _limit = LOOKUP_LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    let limit = Duration::from_millis(1_000);
    let check = |others: &[OtherFolder]| {
        for o in others {
            silence_drive_for_test(o.dir.clone());
        }
        set_lookup_limit_for_test(limit);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                for o in &slow {
                    std::thread::sleep(Duration::from_millis(200));
                    wake_drive_for_test(&o.dir);
                }
            });
            check_folder(&placement, others, Action::Locate(&chosen)).map(|_| ())
        });
        set_lookup_limit_for_test(Duration::ZERO);
        for o in others {
            wake_drive_for_test(&o.dir);
        }
        assert!(started.elapsed() > limit * 2);
        result
    };
    assert_eq!(check(&slow), Ok(()));
    let err = check(&one_dead).unwrap_err();
    assert!(err.contains("\"dead\""), "{err}");
    assert!(err.contains("does not answer"), "{err}");
    let _ = std::fs::remove_dir_all(&base);
}
