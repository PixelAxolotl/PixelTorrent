//! The file check at startup, through `load_resumes` and `tick`, with a real
//! librqbit session and real folders. Resumes are written by the app itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pixeltorrent::commands::LocationMode;
use pixeltorrent::engine::{AddOptions, Backend, Engine, EngineCaps, Job, JobState};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::reattach::{reattach, Action};
use pixeltorrent::store::{ContentLayout, Store};

#[path = "common/disk.rs"]
mod disk;
use disk::{serve, snapshot, torrent_in_order, torrent_of, wait_until};
#[path = "common/location.rs"]
mod location;
use location::set_location;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Torrent {
    bytes: Vec<u8>,
    hash: String,
    files: Vec<(&'static str, Vec<u8>)>,
}

struct World {
    base: PathBuf,
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed ^ (i >> 9) as u8)
        .collect()
}

impl World {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-start-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        Self {
            base: pixeltorrent::reattach::real_path(&base).unwrap(),
        }
    }

    /// Three piece-aligned files, served by a web seed unless `seeded` is off.
    fn torrent(&self, seed: u8, seeded: bool) -> Torrent {
        let files = vec![
            ("a.bin", content(32_768, seed)),
            ("b.bin", content(32_768, seed + 1)),
            ("c.bin", content(16_384, seed + 2)),
        ];
        let host = self.base.join(format!("host{seed}"));
        std::fs::create_dir_all(host.join("Show")).unwrap();
        for (name, data) in &files {
            std::fs::write(host.join("Show").join(name), data).unwrap();
        }
        let url = seeded.then(|| format!("http://127.0.0.1:{}/", serve(host)));
        let (bytes, hash) = torrent_in_order(&files, url.as_deref());
        Torrent { bytes, hash, files }
    }

    fn engine(&self, max_active: u32) -> Engine<PeerSession> {
        let config = SessionConfig {
            enable_incoming: false,
            dht_enabled: false,
            lsd_enabled: false,
            disable_trackers: true,
            ..SessionConfig::default()
        };
        let backend = PeerSession::new_with_config(self.base.join("default"), config).unwrap();
        backend.set_web_seeds(true);
        let caps = EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active,
        };
        Engine::new(backend, Store::open(self.base.join("store")).unwrap(), caps)
    }

    fn save(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }

    fn resume(&self, torrent: &Torrent) -> PathBuf {
        self.base
            .join("store/resumes")
            .join(format!("{}.json", torrent.hash))
    }

    fn resume_json(&self, torrent: &Torrent) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.resume(torrent)).unwrap()).unwrap()
    }
}

fn add(engine: &mut Engine<PeerSession>, torrent: &Torrent, save: &Path, paused: bool) {
    engine.backend().remember_source(
        &torrent.hash,
        Source::TorrentBytes {
            bytes: torrent.bytes.clone(),
        },
    );
    engine
        .add_with_options(
            torrent.hash.clone(),
            "Show".to_owned(),
            save.to_string_lossy().into_owned(),
            AddOptions {
                paused,
                ..AddOptions::default()
            },
        )
        .unwrap();
}

fn job(engine: &Engine<PeerSession>, torrent: &Torrent) -> Job {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == torrent.hash)
        .unwrap()
}

/// Tick like the worker thread does, within the 30 s limit.
fn run_until(
    engine: &mut Engine<PeerSession>,
    what: &str,
    done: impl Fn(&Engine<PeerSession>) -> bool,
) {
    wait_until(what, || {
        engine.tick_elapsed(1);
        done(engine)
    });
}

fn reaches(engine: &mut Engine<PeerSession>, torrent: &Torrent, state: JobState) {
    run_until(engine, &format!("{state:?}"), |e| {
        job(e, torrent).state == state
    });
}

/// Download `torrent` into `save/Show`, then close the app.
fn downloaded(world: &World, torrent: &Torrent, save: &Path) {
    let mut engine = world.engine(5);
    add(&mut engine, torrent, save, false);
    reaches(&mut engine, torrent, JobState::Done);
    engine.tick_elapsed(1);
    engine.save_all().unwrap();
    let r = world.resume_json(torrent);
    if r["progress"].as_array().is_none_or(|a| a.is_empty()) {
        let d = engine.details(&torrent.hash).unwrap();
        eprintln!(
            "DBG empty: job {:?} files {:?} folder {}",
            d.job, d.files, r["folder"]
        );
    }
}

fn restarted(world: &World, max_active: u32) -> Engine<PeerSession> {
    let mut engine = world.engine(max_active);
    assert!(engine.load_resumes().unwrap().is_empty());
    engine
}

#[test]
fn moved_files_are_reported_and_locate_brings_them_back() {
    let world = World::new();
    let t = world.torrent(1, true);
    let (old, new) = (world.save("old"), world.save("new"));
    downloaded(&world, &t, &old);
    assert_eq!(
        world.resume_json(&t)["progress"],
        serde_json::json!([32_768, 32_768, 16_384])
    );
    std::fs::create_dir_all(&new).unwrap();
    std::fs::rename(old.join("Show"), new.join("Show")).unwrap();
    let before = snapshot(&new);

    let mut engine = restarted(&world, 5);
    assert_eq!(job(&engine, &t).state, JobState::Checking);
    reaches(&mut engine, &t, JobState::Missing);
    let error = job(&engine, &t).error.unwrap();
    assert!(error.starts_with("Missing files, expected in"), "{error}");
    assert!(error.contains("a.bin"), "{error}");
    for _ in 0..70 {
        engine.tick_elapsed(1);
    }
    engine.resume(&t.hash).unwrap();
    engine.force_start(&t.hash).unwrap();
    assert_eq!(job(&engine, &t).state, JobState::Missing);
    assert!(!old.join("Show").exists(), "nothing is created while held");
    engine.save_all().unwrap();
    let saved = world.resume_json(&t);
    assert_eq!(saved["paused"], true);
    assert_eq!(
        saved["hold"],
        serde_json::json!({"paused": false, "forced": false})
    );

    let engine = Mutex::new(engine);
    reattach(&engine, &t.hash, Action::Locate(&new)).unwrap();
    let mut engine = engine.into_inner().unwrap();
    reaches(&mut engine, &t, JobState::Done);
    assert!(snapshot(&new) == before);
    drop(engine);

    // And the next start is a normal one.
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::Done);
}

#[test]
fn partly_missing_names_the_files_and_clears_when_they_return() {
    let world = World::new();
    let t = world.torrent(1, true);
    let old = world.save("old");
    downloaded(&world, &t, &old);
    let kept = world.save("b.bin");
    std::fs::rename(old.join("Show/b.bin"), &kept).unwrap();

    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::PartlyMissing);
    let error = job(&engine, &t).error.unwrap();
    assert!(
        error.contains("1 of 3") && error.contains("b.bin"),
        "{error}"
    );
    engine.pause(&t.hash).unwrap();
    assert!(engine.recheck_context(&t.hash).is_err());
    let err = engine
        .relocate_begin(&t.hash, &world.save("x").to_string_lossy())
        .err()
        .unwrap();
    assert!(err.to_string().contains("Locate files"), "{err}");

    std::fs::rename(&kept, old.join("Show/b.bin")).unwrap();
    // The held job is looked at again every 30th tick; it stays paused.
    reaches(&mut engine, &t, JobState::Paused);
    engine.resume(&t.hash).unwrap();
    reaches(&mut engine, &t, JobState::Done);
}

#[test]
fn paused_forced_and_held_jobs_keep_their_place_in_the_queue() {
    let world = World::new();
    // No web seed: these never finish and keep their slot.
    let (running, forced) = (world.torrent(1, false), world.torrent(4, false));
    let (waiting, paused, held) = (
        world.torrent(7, false),
        world.torrent(10, false),
        world.torrent(13, false),
    );
    let save = |t: &Torrent| world.save(&t.hash[..8]);
    {
        let mut engine = world.engine(10);
        for t in [&running, &forced, &waiting, &paused, &held] {
            // One whole file is there, so there is progress to check.
            std::fs::create_dir_all(save(t).join("Show")).unwrap();
            std::fs::write(save(t).join("Show/a.bin"), &t.files[0].1).unwrap();
            add(&mut engine, t, &save(t), false);
        }
        run_until(&mut engine, "progress", |e| {
            [&running, &forced, &waiting, &paused, &held]
                .iter()
                .all(|t| job(e, t).downloaded_bytes >= 32_768)
        });
        engine.force_start(&forced.hash).unwrap();
        engine.pause(&paused.hash).unwrap();
        engine.tick_elapsed(1);
        engine.save_all().unwrap();
    }
    std::fs::remove_file(save(&held).join("Show/a.bin")).unwrap();
    let untouched = std::fs::read(world.resume(&paused)).unwrap();

    let mut engine = restarted(&world, 1);
    run_until(&mut engine, "the first check", |e| {
        e.jobs().iter().all(|j| j.state != JobState::Checking)
    });
    assert_eq!(job(&engine, &running).state, JobState::Active);
    assert_eq!(job(&engine, &forced).state, JobState::Active);
    assert_eq!(job(&engine, &waiting).state, JobState::Queued);
    assert_eq!(job(&engine, &paused).state, JobState::Paused);
    assert_eq!(job(&engine, &held).state, JobState::Missing);

    engine.pause(&running.hash).unwrap();
    reaches(&mut engine, &waiting, JobState::Active);
    assert_eq!(job(&engine, &held).state, JobState::Missing);
    assert!(std::fs::read(world.resume(&paused)).unwrap() == untouched);
}

#[test]
fn a_stalled_drive_holds_up_only_its_own_torrent() {
    let world = World::new();
    let slow = world.torrent(1, true);
    let healthy = world.torrent(4, true);
    let added = world.torrent(7, true);
    let elsewhere = if cfg!(windows) {
        PathBuf::from(r"Q:\pt-stalled")
    } else {
        PathBuf::from("/mnt/pt-stalled")
    };
    downloaded(&world, &healthy, &world.save("healthy"));
    downloaded(&world, &slow, &world.save("slow"));
    // Point the saved job at a drive of its own.
    let mut resume = world.resume_json(&slow);
    resume["output_dir"] = elsewhere.to_string_lossy().into_owned().into();
    std::fs::write(world.resume(&slow), serde_json::to_vec(&resume).unwrap()).unwrap();

    let release = Arc::new(AtomicBool::new(false));
    let mut engine = world.engine(5);
    let (flag, stalled) = (release.clone(), elsewhere.clone());
    engine.set_check_probe(Arc::new(move |root: &Path| {
        while root.starts_with(&stalled) && !flag.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }));
    engine.load_resumes().unwrap();
    add(&mut engine, &added, &world.save("added"), false);

    reaches(&mut engine, &healthy, JobState::Done);
    reaches(&mut engine, &added, JobState::Done);
    assert_eq!(job(&engine, &slow).state, JobState::Checking);
    assert!(engine.recheck_context(&slow.hash).is_err());
    engine.save_all().unwrap();
    assert_eq!(
        world.resume_json(&slow)["progress"],
        serde_json::json!([32_768, 32_768, 16_384])
    );

    release.store(true, Ordering::SeqCst);
    reaches(&mut engine, &slow, JobState::Missing);
}

#[test]
fn deselected_and_never_started_files_are_not_missing() {
    let world = World::new();
    let t = world.torrent(1, true);
    let old = world.save("old");
    {
        let mut engine = world.engine(5);
        engine.backend().remember_source(
            &t.hash,
            Source::TorrentBytes {
                bytes: t.bytes.clone(),
            },
        );
        engine
            .add_with_options(
                t.hash.clone(),
                "Show".to_owned(),
                old.to_string_lossy().into_owned(),
                AddOptions {
                    only_files: Some([0].into()),
                    ..AddOptions::default()
                },
            )
            .unwrap();
        let a = old.join("Show/a.bin");
        run_until(&mut engine, "the selected file", |e| {
            std::fs::read(&a).is_ok_and(|d| d == t.files[0].1) && job(e, &t).state == JobState::Done
        });
        engine.tick_elapsed(1);
        engine.save_all().unwrap();
    }
    let _ = std::fs::remove_file(old.join("Show/b.bin"));
    let _ = std::fs::remove_file(old.join("Show/c.bin"));
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::Done);
}

#[test]
fn a_magnet_with_saved_metadata_starts_without_a_lookup() {
    let world = World::new();
    let t = world.torrent(1, true);
    let old = world.save("old");
    {
        let mut engine = world.engine(5);
        let link = format!("magnet:?xt=urn:btih:{}", t.hash);
        let source = serde_json::to_vec(&Source::Magnet { link }).unwrap();
        engine
            .backend_mut()
            .remember_restored(&t.hash, &source, Some(&t.bytes));
        engine
            .add(
                t.hash.clone(),
                "Show".to_owned(),
                old.to_string_lossy().into_owned(),
            )
            .unwrap();
        reaches(&mut engine, &t, JobState::Done);
        engine.tick_elapsed(1);
        engine.save_all().unwrap();
    }
    assert!(world.resume_json(&t)["metadata"].is_array());
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::Done);

    std::fs::remove_file(old.join("Show/a.bin")).unwrap();
    drop(engine);
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::PartlyMissing);
}

#[test]
fn a_single_file_torrent_is_held_only_when_the_file_moved() {
    for layout in [ContentLayout::Subfolder, ContentLayout::Original] {
        let world = World::new();
        let data = content(50_000, 1);
        let host = world.save("host");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("Show"), &data).unwrap();
        let url = format!("http://127.0.0.1:{}/", serve(host.clone()));
        let (bytes, hash) = torrent_of(&host.join("Show"), Some(&url));
        let t = Torrent {
            bytes,
            hash,
            files: Vec::new(),
        };
        let old = world.save("old");
        {
            let mut engine = world.engine(5);
            engine.backend().remember_source(
                &t.hash,
                Source::TorrentBytes {
                    bytes: t.bytes.clone(),
                },
            );
            let options = AddOptions {
                layout,
                ..AddOptions::default()
            };
            let save = old.to_string_lossy().into_owned();
            engine
                .add_with_options(t.hash.clone(), "Show".to_owned(), save, options)
                .unwrap();
            reaches(&mut engine, &t, JobState::Done);
            engine.tick_elapsed(1);
            engine.save_all().unwrap();
        }

        let mut engine = restarted(&world, 5);
        reaches(&mut engine, &t, JobState::Done);
        let dir = engine.content_dir(&t.hash);
        drop(engine);

        let moved = world.save("new");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::rename(dir.join("Show"), moved.join("Show")).unwrap();
        let mut engine = restarted(&world, 5);
        reaches(&mut engine, &t, JobState::Missing);
        let engine = Mutex::new(engine);
        reattach(&engine, &t.hash, Action::Locate(&moved)).unwrap();
        let mut engine = engine.into_inner().unwrap();
        reaches(&mut engine, &t, JobState::Done);
        let found = engine.content_dir(&t.hash).join("Show");
        assert!(std::fs::read(found).unwrap() == data, "{layout:?}");
    }
}

#[test]
fn an_old_resume_gets_its_progress_saved_soon_after_the_start() {
    let world = World::new();
    let t = world.torrent(1, true);
    downloaded(&world, &t, &world.save("old"));
    let mut resume = world.resume_json(&t);
    resume.as_object_mut().unwrap().remove("progress");
    std::fs::write(world.resume(&t), serde_json::to_vec(&resume).unwrap()).unwrap();

    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::Done);
    for _ in 0..31 {
        engine.tick_elapsed(1);
    }
    assert_eq!(
        world.resume_json(&t)["progress"],
        serde_json::json!([32_768, 32_768, 16_384])
    );
    // Nothing new: seeding does not rewrite the resume every half minute.
    let written = std::fs::metadata(world.resume(&t))
        .unwrap()
        .modified()
        .unwrap();
    std::thread::sleep(Duration::from_millis(30));
    for _ in 0..70 {
        engine.tick_elapsed(1);
    }
    let now = std::fs::metadata(world.resume(&t))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(now, written);
}

/// The resume is the app's own. `b.bin` is turned into a second name of
/// `a.bin` (which is all zeros), so writing `b` would overwrite `a`.
#[test]
fn two_names_of_one_file_are_refused_before_anything_is_written() {
    for locate in [true, false] {
        let world = World::new();
        let files = vec![
            ("a.bin", vec![0u8; 32_768]),
            ("b.bin", content(32_768, 2)),
            ("c.bin", content(16_384, 3)),
        ];
        let host = world.save("host");
        for (name, data) in &files {
            std::fs::create_dir_all(host.join("Show")).unwrap();
            std::fs::write(host.join("Show").join(name), data).unwrap();
        }
        let url = format!("http://127.0.0.1:{}/", serve(host));
        let (bytes, hash) = torrent_in_order(&files, Some(&url));
        let t = Torrent { bytes, hash, files };
        let old = world.save("old");
        {
            let mut engine = world.engine(5);
            engine.backend().remember_source(
                &t.hash,
                Source::TorrentBytes {
                    bytes: t.bytes.clone(),
                },
            );
            // For Locate `b` was never downloaded; for Download again it was.
            let selected = locate.then(|| [0, 2].into());
            let options = AddOptions {
                only_files: selected,
                ..AddOptions::default()
            };
            let save = old.to_string_lossy().into_owned();
            engine
                .add_with_options(t.hash.clone(), "Show".to_owned(), save, options)
                .unwrap();
            reaches(&mut engine, &t, JobState::Done);
            engine.tick_elapsed(1);
            engine.save_all().unwrap();
        }
        let dir = if locate {
            let new = world.save("new");
            std::fs::create_dir_all(&new).unwrap();
            std::fs::rename(old.join("Show"), new.join("Show")).unwrap();
            new.join("Show")
        } else {
            std::fs::remove_file(old.join("Show/c.bin")).unwrap();
            old.join("Show")
        };
        let _ = std::fs::remove_file(dir.join("b.bin"));
        std::fs::hard_link(dir.join("a.bin"), dir.join("b.bin")).unwrap();

        let mut engine = restarted(&world, 5);
        let expected = if locate {
            JobState::Missing
        } else {
            JobState::PartlyMissing
        };
        reaches(&mut engine, &t, expected);
        let engine = Mutex::new(engine);
        let before = snapshot(&world.save("old"));
        let found = snapshot(&dir);
        let action = if locate {
            Action::Locate(&dir)
        } else {
            Action::DownloadAgain
        };
        let err = reattach(&engine, &t.hash, action).unwrap_err().message;
        assert!(err.contains("same file"), "{err}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(snapshot(&dir) == found, "{locate}");
        assert!(snapshot(&world.save("old")) == before, "{locate}");
        assert_eq!(job(&engine.lock().unwrap(), &t).state, expected);
    }
}

#[test]
fn a_held_job_with_nothing_left_to_expect_leaves_the_hold() {
    let world = World::new();
    let t = world.torrent(1, true);
    downloaded(&world, &t, &world.save("old"));
    std::fs::remove_file(world.save("old").join("Show/c.bin")).unwrap();
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::PartlyMissing);
    // The user no longer wants the file that is gone.
    engine.set_only_files(&t.hash, [0, 1].into()).unwrap();
    reaches(&mut engine, &t, JobState::Done);
}

#[test]
fn held_unchecked_and_resolved_magnets_are_not_looked_up_again() {
    let world = World::new();
    let t = world.torrent(1, true);
    let source = serde_json::to_vec(&Source::Magnet {
        link: format!("magnet:?xt=urn:btih:{}", t.hash),
    })
    .unwrap();
    let mut engine = world.engine(0);
    engine
        .backend_mut()
        .remember_restored(&t.hash, &source, None);
    engine
        .add(
            t.hash.clone(),
            "Show".to_owned(),
            world.save("x").to_string_lossy().into_owned(),
        )
        .unwrap();
    assert_eq!(engine.queued_sources().len(), 1);
    engine
        .backend_mut()
        .remember_restored(&t.hash, &source, Some(&t.bytes));
    assert!(engine.queued_sources().is_empty());

    let world = World::new();
    let t = world.torrent(4, true);
    downloaded(&world, &t, &world.save("old"));
    std::fs::remove_file(world.save("old").join("Show/c.bin")).unwrap();
    let mut engine = restarted(&world, 5);
    assert!(engine.queued_sources().is_empty(), "unchecked");
    reaches(&mut engine, &t, JobState::PartlyMissing);
    assert!(engine.queued_sources().is_empty(), "held");
}

#[test]
fn a_result_for_an_older_selection_is_dropped() {
    let world = World::new();
    let torrent = world.torrent(1, true);
    downloaded(&world, &torrent, &world.save("s"));
    std::fs::remove_file(world.save("s").join("Show").join("b.bin")).unwrap();

    let release = Arc::new(AtomicBool::new(false));
    let mut engine = world.engine(5);
    let flag = release.clone();
    engine.set_check_probe(Arc::new(move |_: &Path| {
        while !flag.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }));
    engine.load_resumes().unwrap();
    // The missing file is deselected while the check is running.
    engine
        .set_only_files(&torrent.hash, [0, 2].into_iter().collect())
        .unwrap();
    release.store(true, Ordering::SeqCst);

    run_until(&mut engine, "the second check", |e| {
        job(e, &torrent).state != JobState::Checking
    });
    let state = job(&engine, &torrent).state;
    assert!(
        !matches!(state, JobState::Missing | JobState::PartlyMissing),
        "{state:?}"
    );
}

#[test]
fn a_held_job_that_was_force_started_comes_back_forced() {
    let world = World::new();
    let torrent = world.torrent(1, true);
    {
        let mut engine = world.engine(5);
        add(&mut engine, &torrent, &world.save("s"), false);
        engine.force_start(&torrent.hash).unwrap();
        reaches(&mut engine, &torrent, JobState::Done);
        engine.tick_elapsed(1);
        engine.save_all().unwrap();
    }
    let show = world.save("s").join("Show");
    let away = world.save("away");
    std::fs::rename(&show, &away).unwrap();

    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &torrent, JobState::Missing);
    engine.save_all().unwrap();
    let saved = world.resume_json(&torrent);
    assert_eq!(saved["forced"], false, "older versions must not start it");
    assert_eq!(saved["hold"]["forced"], true);

    std::fs::rename(&away, &show).unwrap();
    reaches(&mut engine, &torrent, JobState::Done);
    engine.save_all().unwrap();
    assert_eq!(world.resume_json(&torrent)["forced"], true);
}

#[test]
fn set_location_works_for_a_paused_torrent_after_a_restart() {
    let world = World::new();
    let torrent = world.torrent(1, true);
    // The files are there and the torrent was never started.
    std::fs::create_dir_all(world.save("s").join("Show")).unwrap();
    for (name, data) in &torrent.files {
        std::fs::write(world.save("s").join("Show").join(name), data).unwrap();
    }
    {
        let mut engine = world.engine(5);
        add(&mut engine, &torrent, &world.save("s"), true);
        engine.save_all().unwrap();
    }
    let engine = restarted(&world, 5);
    assert_eq!(job(&engine, &torrent).state, JobState::Paused);
    std::fs::create_dir_all(world.save("moved")).unwrap();
    std::fs::rename(
        world.save("s").join("Show"),
        world.save("moved").join("Show"),
    )
    .unwrap();

    let engine = std::sync::Mutex::new(engine);
    let store = Store::open(world.base.join("store")).unwrap();
    let target = world.save("moved").to_string_lossy().into_owned();
    set_location(
        &engine,
        &store,
        &torrent.hash,
        &target,
        LocationMode::AlreadyThere,
    )
    .unwrap();
    let engine = engine.lock().unwrap();
    assert_eq!(
        engine.content_dir(&torrent.hash),
        world.save("moved").join("Show")
    );
}

/// The files go after the check at startup, or before a magnet's metadata came.
#[test]
fn starting_a_finished_torrent_looks_for_its_files_first() {
    for (magnet, force) in [(false, false), (false, true), (true, false)] {
        let world = World::new();
        let t = world.torrent(1, true);
        let old = world.save("old");
        downloaded(&world, &t, &old);
        let link = format!("magnet:?xt=urn:btih:{}", t.hash);
        let source = serde_json::to_value(Source::Magnet { link }).unwrap();
        let mut resume = world.resume_json(&t);
        resume["paused"] = true.into();
        if magnet {
            // As an older version saved it.
            resume["backend"] = source.clone();
            for name in ["progress", "finished", "metadata"] {
                resume.as_object_mut().unwrap().remove(name);
            }
        }
        std::fs::write(world.resume(&t), serde_json::to_vec(&resume).unwrap()).unwrap();

        let mut engine = restarted(&world, 5);
        run_until(&mut engine, "the check at startup", |e| {
            e.ensure_not_held(&t.hash).is_ok()
        });
        std::fs::rename(old.join("Show"), world.save("away")).unwrap();
        if force {
            engine.force_start(&t.hash).unwrap();
        } else {
            engine.resume(&t.hash).unwrap();
        }
        if magnet {
            let source = serde_json::to_vec(&source).unwrap();
            let backend = engine.backend_mut();
            backend.remember_restored(&t.hash, &source, Some(&t.bytes));
        }
        reaches(&mut engine, &t, JobState::Missing);
        assert!(!old.join("Show").exists(), "nothing is downloaded again");

        std::fs::rename(world.save("away"), old.join("Show")).unwrap();
        reaches(&mut engine, &t, JobState::Done);
        assert_eq!(engine.is_forced(&t.hash), force);
    }
}

/// As the version before progress was kept saved a torrent that was seeding.
#[test]
fn a_seeding_torrent_from_an_older_version_misses_its_files_too() {
    for there in [false, true] {
        let world = World::new();
        let t = world.torrent(1, true);
        let old = world.save("old");
        downloaded(&world, &t, &old);
        let mut resume = world.resume_json(&t);
        assert_eq!(resume["paused"], false);
        assert!(resume["completed_at"].is_u64());
        for name in ["progress", "finished", "metadata"] {
            resume.as_object_mut().unwrap().remove(name);
        }
        std::fs::write(world.resume(&t), resume.to_string()).unwrap();
        if !there {
            std::fs::rename(old.join("Show"), world.save("away")).unwrap();
        }
        let mut engine = restarted(&world, 5);
        if there {
            reaches(&mut engine, &t, JobState::Done);
        } else {
            reaches(&mut engine, &t, JobState::Missing);
            assert!(!old.join("Show").exists(), "nothing is created");
        }
    }
}

#[test]
fn a_paused_torrent_from_an_older_version_with_a_file_ticked_later_is_not_missing() {
    let world = World::new();
    let t = world.torrent(1, true);
    let old = world.save("old");
    downloaded(&world, &t, &old);
    let mut resume = world.resume_json(&t);
    resume["paused"] = true.into();
    for name in ["progress", "finished", "metadata"] {
        resume.as_object_mut().unwrap().remove(name);
    }
    std::fs::write(world.resume(&t), resume.to_string()).unwrap();
    let late = old.join("Show/b.bin");
    std::fs::write(&late, &t.files[1].1[..16_384]).unwrap();

    // Saved before the files were looked at: the next start must not guess.
    restarted(&world, 5).save_all().unwrap();
    for _start in 0..2 {
        let mut engine = restarted(&world, 5);
        run_until(&mut engine, "the check at startup", |e| {
            e.ensure_not_held(&t.hash).is_ok()
        });
        let shown = job(&engine, &t);
        assert_eq!(shown.state, JobState::Paused);
        assert!(!shown.is_finished());
        engine.save_all().unwrap();
    }
    assert_eq!(std::fs::metadata(&late).unwrap().len(), 16_384);
    let mut engine = restarted(&world, 5);
    engine.resume(&t.hash).unwrap();
    reaches(&mut engine, &t, JobState::Done);
    assert_eq!(std::fs::read(&late).unwrap(), t.files[1].1);
}

/// That version also kept `completed_at` when a file was ticked later.
#[test]
fn an_unfinished_file_from_an_older_version_is_continued() {
    let world = World::new();
    let t = world.torrent(1, true);
    let old = world.save("old");
    downloaded(&world, &t, &old);
    let mut resume = world.resume_json(&t);
    for name in ["progress", "finished", "metadata"] {
        resume.as_object_mut().unwrap().remove(name);
    }
    std::fs::write(world.resume(&t), resume.to_string()).unwrap();
    let late = old.join("Show/b.bin");
    std::fs::write(&late, &t.files[1].1[..16_384]).unwrap();
    let mut engine = restarted(&world, 5);
    reaches(&mut engine, &t, JobState::Done);
    assert_eq!(std::fs::read(&late).unwrap(), t.files[1].1);
}
