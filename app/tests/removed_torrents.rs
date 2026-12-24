//! Locate on a torrent that was removed: the app's own add, download, removal
//! and `reattach::locate`, with a real librqbit session and real folders.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pixeltorrent::commands::{remove_jobs_with_history, toggle_job_tag, CmdError};
use pixeltorrent::engine::{Engine, EngineCaps, JobState};
use pixeltorrent::history::{EpisodeHistory, EpisodeRecord};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::series::Series;
use pixeltorrent::store::Store;

#[path = "common/disk.rs"]
mod disk;
use disk::{serve, snapshot, torrent_in_order, wait_until};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn locate(
    engine: &Mutex<Engine<PeerSession>>,
    backend: &PeerSession,
    store: &Store,
    id: &str,
    chosen: &Path,
) -> Result<String, CmdError> {
    let store = Mutex::new(store.clone());
    pixeltorrent::reattach::locate(engine, backend, &store, id, chosen)
}

struct World {
    base: PathBuf,
    torrent: Vec<u8>,
    hash: String,
    url: String,
    forced: bool,
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed ^ (i >> 9) as u8)
        .collect()
}

impl World {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "pt-removed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let base = pixeltorrent::reattach::real_path(&base).unwrap();
        let files = vec![("a.mkv", content(32_768, 1)), ("b.bin", content(32_768, 2))];
        let host = base.join("host");
        std::fs::create_dir_all(host.join("Show")).unwrap();
        for (name, data) in &files {
            std::fs::write(host.join("Show").join(name), data).unwrap();
        }
        let url = format!("http://127.0.0.1:{}/", serve(host.clone()));
        let (torrent, hash) = torrent_in_order(&files, Some(&url));
        std::fs::write(host.join("show.torrent"), &torrent).unwrap();
        Self {
            base,
            torrent,
            hash,
            url,
            forced: false,
        }
    }

    /// A fresh app: new session and store over the same folders.
    fn app(&self) -> (Mutex<Engine<PeerSession>>, PeerSession, Store) {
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
            max_active: 5,
        };
        let store = Store::open(self.base.join("store")).unwrap();
        let mut engine = Engine::new(backend.clone(), store.clone(), caps);
        engine.load_resumes().unwrap();
        (Mutex::new(engine), backend, store)
    }

    fn old(&self) -> PathBuf {
        self.base.join("old").join("Show")
    }

    fn new_folder(&self) -> PathBuf {
        self.base.join("new").join("Show")
    }

    fn kept(&self) -> PathBuf {
        self.base
            .join("store/kept")
            .join(format!("{}.json", self.hash))
    }

    fn record(&self, store: &Store) {
        let record = EpisodeRecord {
            series_id: "s".to_owned(),
            job_id: self.hash.clone(),
            release_title: "Show".to_owned(),
            ..EpisodeRecord::default()
        };
        EpisodeHistory::transact_history(store, |history| history.record_download(record.clone()))
            .unwrap();
    }

    /// Add, download, tag, then remove keeping the data.
    fn downloaded_and_removed(&self, recorded: bool) {
        let (engine, _, store) = self.app();
        self.download(&engine);
        if recorded {
            self.record(&store);
        }
        toggle_job_tag(&store, &self.hash, "keeper").unwrap();
        let mut engine = engine.lock().unwrap();
        let report =
            remove_jobs_with_history(&mut engine, &store, std::slice::from_ref(&self.hash), false)
                .unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(store.load_tags().unwrap().tags_for(&self.hash).is_empty());
    }

    fn download(&self, engine: &Mutex<Engine<PeerSession>>) {
        {
            let mut engine = engine.lock().unwrap();
            engine.backend().remember_source(
                &self.hash,
                Source::TorrentBytes {
                    bytes: self.torrent.clone(),
                },
            );
            let save = self.base.join("old").to_string_lossy().into_owned();
            engine
                .add(self.hash.clone(), "Show".to_owned(), save)
                .unwrap();
            if self.forced {
                engine.force_start(&self.hash).unwrap();
            }
        }
        self.done(engine);
        let mut engine = engine.lock().unwrap();
        engine.tick_elapsed(1);
        engine.save_all().unwrap();
    }

    fn done(&self, engine: &Mutex<Engine<PeerSession>>) {
        wait_until("done", || {
            let mut engine = engine.lock().unwrap();
            engine.tick_elapsed(1);
            engine.jobs().iter().all(|j| j.state == JobState::Done)
        });
    }

    fn move_files(&self) {
        std::fs::create_dir_all(self.base.join("new")).unwrap();
        std::fs::rename(self.old(), self.new_folder()).unwrap();
    }

    /// Everything a finished Locate of a removed torrent has to leave behind.
    fn assert_back(&self, engine: &Mutex<Engine<PeerSession>>, store: &Store) {
        self.done(engine);
        {
            let engine = engine.lock().unwrap();
            assert_eq!(engine.jobs().len(), 1, "never a second job");
            assert_eq!(engine.content_dir(&self.hash), self.new_folder());
        }
        assert_eq!(store.load_tags().unwrap().tags_for(&self.hash), ["keeper"]);
        let history = match store.episode_history_entry() {
            pixeltorrent::store::EpisodeHistoryEntry::Loaded(history) => history,
            _ => panic!("history"),
        };
        assert_eq!(history.records.len(), 1);
        assert_eq!(
            history.records[0].location.as_deref().map(Path::new),
            Some(self.new_folder().as_path())
        );
        assert!(!self.kept().exists());
        assert!(!self.old().exists(), "nothing was downloaded again");
    }

    fn finish_from_a_fresh_start(&self) {
        let (engine, backend, store) = self.app();
        assert!(engine.lock().unwrap().jobs().len() <= 1);
        locate(&engine, &backend, &store, &self.hash, &self.new_folder()).unwrap();
        self.assert_back(&engine, &store);
    }
}

#[test]
fn a_removed_torrent_comes_back_where_its_files_are() {
    let world = World::new();
    world.downloaded_and_removed(true);
    assert!(world.kept().exists());
    world.move_files();
    let before = snapshot(&world.new_folder());

    let (engine, backend, store) = world.app();
    assert!(engine.lock().unwrap().jobs().is_empty());
    locate(
        &engine,
        &backend,
        &store,
        &world.hash,
        &world.base.join("new"),
    )
    .unwrap();
    world.assert_back(&engine, &store);
    assert!(snapshot(&world.new_folder()) == before);
}

#[test]
fn nothing_is_kept_for_a_torrent_that_is_in_no_episode_history() {
    let world = World::new();
    world.downloaded_and_removed(false);
    assert!(!world.kept().exists());
}

#[test]
fn a_folder_that_fails_the_check_changes_nothing() {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    std::fs::remove_file(world.new_folder().join("b.bin")).unwrap();
    let (engine, backend, store) = world.app();
    let before = snapshot(&world.base);
    let err = locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
    assert!(err.message.contains("b.bin: not found"), "{}", err.message);
    assert!(engine.lock().unwrap().jobs().is_empty());
    assert!(snapshot(&world.base) == before);
}

#[test]
fn stopped_after_writing_the_held_job() {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    // The first write makes the file; the second cannot copy it to `.bak`.
    let blocker = world
        .base
        .join("store/resumes")
        .join(format!("{}.bak", world.hash));
    let _ = std::fs::remove_file(&blocker);
    std::fs::create_dir_all(&blocker).unwrap();
    {
        let (engine, backend, store) = world.app();
        locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
    }
    std::fs::remove_dir(&blocker).unwrap();
    assert!(world.kept().exists());
    let (engine, _, _) = world.app();
    let jobs = engine.lock().unwrap().jobs();
    assert_eq!(jobs.len(), 1);
    assert!(matches!(jobs[0].state, JobState::Missing), "{jobs:?}");
    drop(engine);
    world.finish_from_a_fresh_start();
}

/// Other files with the same names and lengths at the old place must not end
/// the hold, and neither must a torrent with nothing verified yet.
#[test]
fn an_unfinished_bring_back_is_never_opened_at_the_old_place() {
    for verified in [true, false] {
        let world = World::new();
        world.downloaded_and_removed(true);
        world.move_files();
        let resumes = world.base.join("store/resumes");
        let blocker = resumes.join(format!("{}.bak", world.hash));
        let _ = std::fs::remove_file(&blocker);
        std::fs::create_dir_all(&blocker).unwrap();
        {
            let (engine, backend, store) = world.app();
            locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
        }
        std::fs::remove_dir(&blocker).unwrap();
        if !verified {
            let path = resumes.join(format!("{}.json", world.hash));
            let mut resume: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            resume["progress"] = serde_json::json!([0, 0]);
            std::fs::write(&path, serde_json::to_vec(&resume).unwrap()).unwrap();
        }
        std::fs::create_dir_all(world.old()).unwrap();
        for name in ["a.mkv", "b.bin"] {
            std::fs::write(world.old().join(name), content(32_768, 9)).unwrap();
        }
        let theirs = snapshot(&world.old());

        let (engine, _, _) = world.app();
        for _ in 0..70 {
            engine.lock().unwrap().tick_elapsed(1);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let jobs = engine.lock().unwrap().jobs();
        assert_eq!(jobs[0].state, JobState::Missing, "{jobs:?}");
        assert!(jobs[0].error.as_ref().unwrap().contains("Locate"));
        engine.lock().unwrap().save_all().unwrap();
        drop(engine);
        assert!(snapshot(&world.old()) == theirs, "{verified}");

        std::fs::remove_dir_all(world.old()).unwrap();
        world.finish_from_a_fresh_start();
    }
}

/// The torrent is open again, but one of the later writes fails.
fn stopped_at(store_file: &str) {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    let path = world.base.join("store").join(store_file);
    let saved = std::fs::read(&path).unwrap();
    {
        let (engine, backend, store) = world.app();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let err = locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
        assert!(err.message.contains("Locate again"), "{}", err.message);
        assert_eq!(engine.lock().unwrap().jobs().len(), 1);
    }
    assert!(world.kept().exists());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, saved).unwrap();
    world.finish_from_a_fresh_start();
}

#[test]
fn stopped_before_the_tags_were_written() {
    stopped_at("tags.json");
}

#[test]
fn stopped_before_the_history_was_written() {
    stopped_at("episode_history.json");
}

#[test]
fn stopped_before_the_kept_file_was_deleted() {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    let kept = std::fs::read(world.kept()).unwrap();
    {
        let (engine, backend, store) = world.app();
        locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap();
        world.done(&engine);
        engine.lock().unwrap().save_all().unwrap();
    }
    std::fs::write(world.kept(), kept).unwrap();
    world.finish_from_a_fresh_start();
}

#[test]
fn without_kept_data_the_series_link_is_used_and_hash_checked() {
    for (kept, link, works) in [
        (None, "show.torrent", true),
        (Some(&b"not json"[..]), "show.torrent", true),
        (None, "gone.torrent", false),
        (None, "other.torrent", false),
    ] {
        let world = World::new();
        world.downloaded_and_removed(true);
        world.move_files();
        // Another torrent behind the link: its hash does not match.
        let (other, _) = torrent_in_order(&[("x.bin", content(100, 9))], None);
        std::fs::write(world.base.join("host/other.torrent"), other).unwrap();
        match kept {
            Some(bytes) => std::fs::write(world.kept(), bytes).unwrap(),
            None => std::fs::remove_file(world.kept()).unwrap(),
        }
        let (engine, backend, store) = world.app();
        let mut series = Series::new("s", "Show");
        series.episodes.insert(
            "S01E01".to_owned(),
            serde_json::from_value(serde_json::json!({
                "job_id": world.hash,
                "link": format!("{}{link}", world.url),
            }))
            .unwrap(),
        );
        store.save_series(&[series]).unwrap();

        let result = locate(&engine, &backend, &store, &world.hash, &world.new_folder());
        if works {
            result.unwrap();
            world.done(&engine);
            let engine = engine.lock().unwrap();
            assert_eq!(engine.content_dir(&world.hash), world.new_folder());
        } else {
            let err = result.unwrap_err().message;
            assert!(err.contains("add it again"), "{err}");
            assert!(engine.lock().unwrap().jobs().is_empty());
        }
    }
}

#[test]
fn a_removal_goes_on_when_the_copy_cannot_be_kept() {
    let world = World::new();
    let (engine, _, store) = world.app();
    world.download(&engine);
    world.record(&store);
    toggle_job_tag(&store, &world.hash, "keeper").unwrap();
    std::fs::write(world.base.join("store/kept"), b"not a folder").unwrap();
    let mut engine = engine.lock().unwrap();
    let ids = std::slice::from_ref(&world.hash);
    let report = remove_jobs_with_history(&mut engine, &store, ids, false).unwrap();
    let err = &report.errors[0].message;
    assert!(err.contains("Locate cannot bring it back"), "{err}");
    assert!(engine.jobs().is_empty());
    assert!(store.load_tags().unwrap().tags_for(&world.hash).is_empty());
}

#[test]
fn only_a_record_that_is_not_found_offers_locate() {
    let world = World::new();
    let there = world.base.join("host/Show/a.mkv");
    let there = there.to_string_lossy().into_owned();
    let gone = world.base.join("gone/a.mkv").to_string_lossy().into_owned();
    let record = |job: &str, location: &str| EpisodeRecord {
        job_id: job.to_owned(),
        location: Some(location.to_owned()),
        video_files: Some(vec![location.to_owned()]),
        completed_at: Some(1),
        ..EpisodeRecord::default()
    };
    let rows = pixeltorrent::commands::episode_history_rows_from(&[
        record("a", &gone),
        record("b", &there),
        record("", &gone),
    ]);
    let offered: Vec<bool> = rows.iter().map(|r| r.can_locate).collect();
    assert_eq!(offered, [true, false, false]);
}

#[test]
fn locate_leaves_a_listed_torrent_that_misses_nothing_where_it_is() {
    let world = World::new();
    let (engine, backend, store) = world.app();
    world.download(&engine);
    std::fs::create_dir_all(world.new_folder()).unwrap();
    let err = locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
    assert!(err.message.contains("Set location"), "{}", err.message);
    assert_eq!(engine.lock().unwrap().content_dir(&world.hash), world.old());
}

#[test]
fn a_torrent_removed_the_moment_it_is_back_can_be_brought_back_again() {
    for _ in 0..5 {
        let world = World::new();
        world.downloaded_and_removed(true);
        world.move_files();
        let (engine, backend, store) = world.app();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_until("the torrent is back", || {
                    for _ in 0..200_000 {
                        let mut engine = engine.lock().unwrap();
                        if engine.has_job(&world.hash) && !engine.is_missing_files(&world.hash) {
                            let ids = std::slice::from_ref(&world.hash);
                            remove_jobs_with_history(&mut engine, &store, ids, false).unwrap();
                            return true;
                        }
                    }
                    false
                });
            });
            locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap();
        });
        assert!(engine.lock().unwrap().jobs().is_empty());
        assert!(store.load_tags().unwrap().tags_for(&world.hash).is_empty());
        assert!(world.kept().exists());
        drop(engine);
        world.finish_from_a_fresh_start();
    }
}

#[test]
fn a_force_started_torrent_comes_back_force_started() {
    let mut world = World::new();
    world.forced = true;
    let (engine, _, store) = world.app();
    world.download(&engine);
    world.record(&store);
    drop(engine);
    world.move_files();
    let (engine, backend, store) = world.app();
    wait_until("missing", || {
        let mut engine = engine.lock().unwrap();
        engine.tick_elapsed(1);
        engine.jobs()[0].state == JobState::Missing
    });
    engine.lock().unwrap().remove(&world.hash, false).unwrap();
    locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap();
    assert!(engine.lock().unwrap().is_forced(&world.hash));
}

/// Locate failed before it wrote the tags, and then the torrent was removed.
#[test]
fn tags_that_were_not_written_back_yet_survive_a_second_removal() {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    let path = world.base.join("store/tags.json");
    let saved = std::fs::read(&path).unwrap();
    let (engine, backend, store) = world.app();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    locate(&engine, &backend, &store, &world.hash, &world.new_folder()).unwrap_err();
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, saved).unwrap();
    engine.lock().unwrap().remove(&world.hash, false).unwrap();
    drop(engine);
    world.finish_from_a_fresh_start();
}

/// A tag click holds the store lock while it reads and rewrites the tags.
#[test]
fn a_tag_edit_made_while_locate_writes_the_tags_is_not_lost() {
    let world = World::new();
    world.downloaded_and_removed(true);
    world.move_files();
    let (engine, backend, store) = world.app();
    let store = Mutex::new(store);
    std::thread::scope(|scope| {
        let edit = store.lock().unwrap();
        let mut tags = edit.load_tags().unwrap();
        let locating = scope.spawn(|| {
            let folder = world.new_folder();
            pixeltorrent::reattach::locate(&engine, &backend, &store, &world.hash, &folder)
        });
        let until = Instant::now() + Duration::from_secs(3);
        while !locating.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        tags.assign("other", "mine").unwrap();
        edit.save_tags(&tags).unwrap();
        drop(edit);
        locating.join().unwrap().unwrap();
    });
    let tags = store.lock().unwrap().load_tags().unwrap();
    assert_eq!(tags.tags_for(&world.hash), ["keeper"]);
    assert_eq!(tags.tags_for("other"), ["mine"]);
}
