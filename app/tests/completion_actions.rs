use pixeltorrent::automation::Automation;
use pixeltorrent::autorun;
use pixeltorrent::commands::LocationMode;
use pixeltorrent::create::{create, CreateInput};
use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, RememberSource,
    TorrentStats,
};
use pixeltorrent::library_folders::{self, LibraryFolders};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[path = "common/location.rs"]
mod location;
use location::set_location;

static NEXT: AtomicU64 = AtomicU64::new(0);

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pt-complete-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Held by each test that moves files: a move that runs puts off the others.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Fake {
    next: usize,
    removed: Vec<usize>,
    specs: Vec<(String, AddSpec)>,
    overwrite: Vec<(String, bool)>,
    files: Vec<String>,
    stats: TorrentStats,
    limit_calls: Vec<(usize, u32, u32)>,
    not_live: bool,
    remembered: Arc<Mutex<Vec<String>>>,
    torrent: Arc<Mutex<Option<Vec<u8>>>>,
}

impl RememberSource for Fake {
    fn remember_torrent_bytes(&self, infohash: &str, _bytes: Vec<u8>) {
        self.remembered.lock().unwrap().push(infohash.to_owned());
    }
}

impl Backend for Fake {
    type Handle = usize;
    fn configure_add(&mut self, id: &str, spec: &AddSpec) {
        self.specs.push((id.to_owned(), spec.clone()));
    }
    fn set_import_overwrite(&mut self, id: &str, overwrite: bool) {
        self.overwrite.push((id.to_owned(), overwrite));
    }
    fn add_torrent(&mut self, _id: &str) -> Result<usize, EngineError> {
        self.next += 1;
        Ok(self.next)
    }
    fn restore_torrent(&mut self, id: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(id)
    }
    fn pause_torrent(&mut self, _h: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _h: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, h: &usize) -> Result<(), EngineError> {
        self.removed.push(*h);
        Ok(())
    }
    fn set_peer_limit(&mut self, _h: &usize, _l: u32) {}
    fn set_torrent_limits(&mut self, h: &usize, d: u32, u: u32) -> bool {
        if self.not_live {
            return false;
        }
        self.limit_calls.push((*h, d, u));
        true
    }
    fn set_output_dir(&mut self, _id: &str, _dir: String) {}
    fn source_data(&self, _id: &str) -> Option<Vec<u8>> {
        let torrent = self.torrent.lock().unwrap().clone();
        match torrent {
            Some(bytes) => Some(pixeltorrent::peersession::encode_source(
                &pixeltorrent::peersession::Source::TorrentBytes { bytes },
            )),
            None => Some(br#"{"Magnet":{"link":"magnet:?xt=urn:btih:aa"}}"#.to_vec()),
        }
    }
    fn file_list(&self, _h: &usize) -> Option<Vec<ListedFile>> {
        Some(
            self.files
                .iter()
                .enumerate()
                .map(|(index, path)| ListedFile {
                    index,
                    path: path.clone(),
                    len: 1,
                })
                .collect(),
        )
    }
    fn current_only(&self, _h: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _h: &usize, _o: &HashSet<usize>) {}
    fn current_priorities(&self, _h: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _h: &usize, _o: &[usize]) {}
    fn peer_rows(&self, _h: &usize) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _h: &usize) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _h: &usize) -> u64 {
        0
    }
    fn resolve_files(&self, _l: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("n/a".into()))
    }
    fn stats(&self, _h: &usize) -> TorrentStats {
        self.stats.clone()
    }
    fn resume_data(&self, _h: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

fn finished_stats() -> TorrentStats {
    TorrentStats {
        size_bytes: 100,
        downloaded_bytes: 100,
        ..Default::default()
    }
}

fn make_torrent(dir: &std::path::Path) -> Vec<u8> {
    let made = create(&CreateInput {
        source: dir.to_string_lossy().into_owned(),
        piece: "16 KiB".into(),
        ..Default::default()
    })
    .unwrap();
    std::fs::read(&made.path).unwrap()
}

fn engine_with(dir: &PathBuf, backend: Fake) -> Engine<Fake> {
    Engine::new(
        backend,
        Store::open(dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    )
}

#[test]
fn completion_fires_once_with_content_dir() {
    let dir = fresh_dir("once");
    let save = dir.join("dl");
    let backend = Fake {
        stats: finished_stats(),
        ..Default::default()
    };
    let mut engine = engine_with(&dir, backend);
    engine
        .add(
            "aa".into(),
            "Show".into(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
    assert!(engine.take_completions().is_empty());
    engine.tick_elapsed(1);
    let done = engine.take_completions();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].id, "aa");
    assert_eq!(done[0].size_bytes, 100);
    assert!(done[0]
        .dir
        .starts_with(&save.to_string_lossy().into_owned()));
    engine.tick_elapsed(1);
    assert!(engine.take_completions().is_empty(), "fires only once");
}

#[test]
fn move_on_complete_relocates_and_keeps_seeding() {
    let _alone = alone();
    let dir = fresh_dir("move");
    let save = dir.join("dl");
    let dest = dir.join("done");
    let torrent = Arc::new(Mutex::new(None));
    let backend = Fake {
        stats: finished_stats(),
        files: vec!["a.bin".into(), "sub/b.bin".into()],
        torrent: torrent.clone(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    {
        let mut e = engine.lock().unwrap();
        e.add(
            "aa".into(),
            "Show".into(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
        e.tick_elapsed(1);
        let content = e.content_dir("aa");
        std::fs::create_dir_all(content.join("sub")).unwrap();
        std::fs::write(content.join("a.bin"), b"A").unwrap();
        std::fs::write(content.join("sub/b.bin"), b"B").unwrap();
        *torrent.lock().unwrap() = Some(make_torrent(&content));
    }
    let store = Store::open(&dir).unwrap();
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.iter().any(|n| n.starts_with("moved")), "{notes:?}");

    let e = engine.lock().unwrap();
    let new_content = e.content_dir("aa");
    assert!(new_content.starts_with(&dest));
    assert_eq!(std::fs::read(new_content.join("sub/b.bin")).unwrap(), b"B");
    // The torrent was taken out of the backend and re-added at the new
    // folder over the moved files, so it keeps seeding.
    assert_eq!(e.backend().removed.len(), 1);
    let (_, spec) = e.backend().specs.last().unwrap();
    assert_eq!(spec.output_dir, dest.to_string_lossy());
    assert_eq!(
        e.backend().overwrite.last().unwrap(),
        &("aa".to_owned(), true)
    );
    let job = e.jobs().into_iter().find(|j| j.id == "aa").unwrap();
    assert_eq!(job.state, JobState::Active);
}

#[test]
fn failed_move_goes_back_to_the_old_folder() {
    let _alone = alone();
    let dir = fresh_dir("movefail");
    let save = dir.join("dl");
    let dest = dir.join("done");
    let torrent = Arc::new(Mutex::new(None));
    let backend = Fake {
        stats: finished_stats(),
        files: vec!["a.bin".into()],
        torrent: torrent.clone(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    {
        let mut e = engine.lock().unwrap();
        e.add(
            "aa".into(),
            "Show".into(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
        e.tick_elapsed(1);
        let content = e.content_dir("aa");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(content.join("a.bin"), b"A").unwrap();
        *torrent.lock().unwrap() = Some(make_torrent(&content));
        // A file of that name already sits in the destination.
        let target = dest.join(content.strip_prefix(&save).unwrap());
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("a.bin"), b"other").unwrap();
    }
    let store = Store::open(&dir).unwrap();
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.iter().any(|n| n.contains("failed")), "{notes:?}");
    let e = engine.lock().unwrap();
    assert!(
        e.content_dir("aa").starts_with(&save),
        "still in the old folder"
    );
    assert_eq!(
        std::fs::read(e.content_dir("aa").join("a.bin")).unwrap(),
        b"A"
    );
    let spec = &e.backend().specs.last().unwrap().1;
    assert_eq!(spec.output_dir, save.to_string_lossy());
    assert_eq!(
        e.jobs().into_iter().find(|j| j.id == "aa").unwrap().state,
        JobState::Active
    );
}

#[test]
fn script_gets_the_final_path() {
    let dir = fresh_dir("script");
    let out = dir.join("out.txt");
    let backend = Fake {
        stats: finished_stats(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    {
        let mut e = engine.lock().unwrap();
        e.add(
            "aa".into(),
            "Show".into(),
            dir.to_string_lossy().into_owned(),
        )
        .unwrap();
        e.tick_elapsed(1);
    }
    let store = Store::open(&dir).unwrap();
    let auto = Automation {
        script_enabled: true,
        script_cmd: format!("echo %N %I > \"{}\"", out.display()),
        ..Default::default()
    };
    assert!(autorun::handle_completions(&engine, &store, &auto).is_empty());
    for _ in 0..50 {
        if std::fs::read_to_string(&out)
            .map(|t| !t.is_empty())
            .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("Show") && text.contains("aa"), "{text}");
}

#[test]
fn torrent_limits_apply_only_on_change_and_retry_when_not_live() {
    let dir = fresh_dir("limits");
    let backend = Fake {
        stats: TorrentStats {
            size_bytes: 100,
            downloaded_bytes: 5,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut engine = engine_with(&dir, backend);
    engine.add("aa".into(), "A".into(), String::new()).unwrap();
    let mut want = std::collections::BTreeMap::new();
    want.insert("aa".to_owned(), (300, 20));
    engine.apply_torrent_limits(&want);
    engine.apply_torrent_limits(&want);
    assert_eq!(
        engine.backend().limit_calls.len(),
        1,
        "unchanged: not re-applied"
    );
    want.clear();
    engine.apply_torrent_limits(&want);
    assert_eq!(
        engine.backend().limit_calls.last().unwrap().1,
        0,
        "back to unlimited"
    );

    let mut engine = engine_with(
        &fresh_dir("limits2"),
        Fake {
            not_live: true,
            ..Default::default()
        },
    );
    engine.add("aa".into(), "A".into(), String::new()).unwrap();
    let mut want = std::collections::BTreeMap::new();
    want.insert("aa".to_owned(), (300, 20));
    engine.apply_torrent_limits(&want);
    assert!(engine.backend().limit_calls.is_empty());
}

fn tiny_torrent() -> Vec<u8> {
    let mut v = b"d4:infod6:lengthi5e4:name5:a.bin12:piece lengthi16384e6:pieces20:".to_vec();
    v.extend_from_slice(&[7u8; 20]);
    v.extend_from_slice(b"ee");
    v
}

#[test]
fn watch_folder_adds_and_marks_files() {
    let dir = fresh_dir("watch");
    let watch = dir.join("watch");
    std::fs::create_dir_all(&watch).unwrap();
    let good = watch.join("good.torrent");
    let bad = watch.join("bad.torrent");
    std::fs::write(&good, tiny_torrent()).unwrap();
    std::fs::write(&bad, b"not a torrent").unwrap();
    for f in [&good, &bad] {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(f)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let remembered = Arc::new(Mutex::new(Vec::new()));
    let backend = Fake {
        remembered: remembered.clone(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    let store = Mutex::new(Store::open(&dir).unwrap());
    let out = autorun::scan_watch_folder(&engine, &store, &watch);
    assert_eq!(out.len(), 2);
    let ok = out.iter().find(|o| o.file == "good.torrent").unwrap();
    assert!(ok.added.is_some() && ok.error.is_none(), "{ok:?}");
    let failed = out.iter().find(|o| o.file == "bad.torrent").unwrap();
    assert!(failed.added.is_none() && failed.error.is_some());
    assert!(watch.join("good.torrent.added").exists());
    assert!(watch.join("bad.torrent.failed").exists());
    assert_eq!(engine.lock().unwrap().jobs().len(), 1);
    assert_eq!(remembered.lock().unwrap().len(), 1);
    // Second pass finds nothing left to do.
    assert!(autorun::scan_watch_folder(&engine, &store, &watch).is_empty());
}

// I5: when move-on-completion commits to the destination, history must
// point there (the destination, not the source folder), even when the
// old-copy cleanup afterwards fails.
fn move_hist_setup(tag: &str) -> (PathBuf, Mutex<Engine<Fake>>, Store, PathBuf) {
    use pixeltorrent::history::{EpisodeHistory, EpisodeRecord};
    let dir = fresh_dir(tag);
    let save = dir.join("dl");
    let dest = dir.join("done");
    let torrent = Arc::new(Mutex::new(None));
    let backend = Fake {
        stats: finished_stats(),
        files: vec!["Show/a.mkv".into()],
        torrent: torrent.clone(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    let store = Store::open(&dir).unwrap();
    {
        let mut e = engine.lock().unwrap();
        e.add(
            "aa".into(),
            "Show".into(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
        e.tick_elapsed(1);
        let content = e.content_dir("aa");
        std::fs::create_dir_all(content.join("Show")).unwrap();
        std::fs::write(content.join("Show/a.mkv"), b"A").unwrap();
        *torrent.lock().unwrap() = Some(make_torrent(&content));
    }
    let mut history = EpisodeHistory::default();
    history.record_download(EpisodeRecord {
        series_id: "s1".into(),
        job_id: "aa".into(),
        episode_keys: vec!["S01E01".into()],
        added_at: 100,
        ..Default::default()
    });
    store
        .transact_episode_history(|current| {
            *current = history;
            true
        })
        .unwrap();
    (dir, engine, store, dest)
}

fn move_hist_loaded(store: &Store) -> pixeltorrent::history::EpisodeHistory {
    use pixeltorrent::store::EpisodeHistoryEntry;
    match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(h) => h,
        EpisodeHistoryEntry::Missing => pixeltorrent::history::EpisodeHistory::default(),
        EpisodeHistoryEntry::Unreadable(e) => panic!("history unreadable: {e}"),
    }
}

#[test]
fn moved_completion_history_points_at_destination() {
    let _alone = alone();
    let (_dir, engine, store, dest) = move_hist_setup("movehist");
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.iter().any(|n| n.starts_with("moved")), "{notes:?}");
    let loaded = move_hist_loaded(&store);
    let dest_content = dest.join("Show");
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(dest_content.to_string_lossy().as_ref()),
        "{loaded:?}"
    );
    assert_eq!(
        loaded.records[0].presence(),
        pixeltorrent::history::Presence::Found,
        "{loaded:?}"
    );
}

#[test]
fn committed_move_cleanup_failure_history_at_destination() {
    let _alone = alone();
    // I5 regression: the destination is committed, then clearing the
    // relocation journal fails (forced via the test hook). History must
    // still point at the destination, not the source.
    let (dir, engine, store, dest) = move_hist_setup("movehistfail");
    let hook_key = format!("aa@{}", dir.join("dl").join("Show").to_string_lossy());
    pixeltorrent::relocation::fail_journal_clear_for_test(Some(hook_key));
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    pixeltorrent::relocation::fail_journal_clear_for_test(None);
    assert!(
        notes.iter().any(|n| n.contains("cleanup failed")),
        "{notes:?}"
    );
    let loaded = move_hist_loaded(&store);
    let dest_content = dest.join("Show");
    assert_eq!(
        loaded.records[0].location.as_deref(),
        Some(dest_content.to_string_lossy().as_ref()),
        "history at committed destination: {loaded:?}"
    );
    assert_eq!(
        loaded.records[0].presence(),
        pixeltorrent::history::Presence::Found
    );
}

#[test]
fn watch_folder_leaves_brand_new_files_for_next_pass() {
    let dir = fresh_dir("fresh");
    let watch = dir.join("watch");
    std::fs::create_dir_all(&watch).unwrap();
    std::fs::write(watch.join("new.torrent"), tiny_torrent()).unwrap();
    let engine = Mutex::new(engine_with(&dir, Fake::default()));
    let store = Mutex::new(Store::open(&dir).unwrap());
    assert!(autorun::scan_watch_folder(&engine, &store, &watch).is_empty());
    assert!(watch.join("new.torrent").exists());
}

#[test]
fn a_move_after_completion_that_cannot_be_saved_keeps_the_originals() {
    let _alone = alone();
    let (dir, engine, store, dest) = move_hist_setup("move-unsaved");
    engine.lock().unwrap().save_all().unwrap();
    let old = engine.lock().unwrap().content_dir("aa");
    std::fs::create_dir_all(dir.join("resumes").join("aa.tmp")).unwrap();
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(
        notes.iter().any(|n| n.contains("cannot be saved")),
        "{notes:?}"
    );
    assert_eq!(engine.lock().unwrap().content_dir("aa"), old);
    assert!(std::fs::read_dir(&old).unwrap().next().is_some());
    assert!(store.load_relocation_journal().unwrap().is_none());
}

/// If it ran now, it would run again after a restart.
#[test]
fn the_command_does_not_run_when_that_cannot_be_saved() {
    let _alone = alone();
    let (dir, engine, store, _) = move_hist_setup("script-unsaved");
    engine.lock().unwrap().save_all().unwrap();
    let blocker = dir.join("resumes").join("aa.tmp");
    std::fs::create_dir_all(&blocker).unwrap();
    let out = dir.join("out.txt");
    let auto = Automation {
        script_enabled: true,
        script_cmd: format!("echo ran >> \"{}\"", out.display()),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(
        notes.iter().any(|n| n.contains("was not started")),
        "{notes:?}"
    );
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!out.exists());

    // Still to be done at the next start, also after later saves.
    std::fs::remove_dir(&blocker).unwrap();
    engine.lock().unwrap().save_all().unwrap();
    let resume = std::fs::read(dir.join("resumes").join("aa.json")).unwrap();
    let resume: serde_json::Value = serde_json::from_slice(&resume).unwrap();
    assert_eq!(resume["unhandled"], false);
}

#[test]
fn a_completion_uses_the_folder_the_files_were_moved_to_since() {
    let _alone = alone();
    let (dir, engine, store, dest) = move_hist_setup("movehist-since");
    set_location(
        &engine,
        &store,
        "aa",
        &dest.to_string_lossy(),
        LocationMode::Move,
    )
    .unwrap();
    autorun::handle_completions(&engine, &store, &Automation::default());
    let location = move_hist_loaded(&store).records[0].location.clone();
    assert_eq!(location, Some(dest.join("Show").to_string_lossy().into()));

    // Removed and added again elsewhere: that is not the one that finished.
    let (_, engine, store, _) = move_hist_setup("movehist-again");
    {
        let mut e = engine.lock().unwrap();
        let was = e.content_dir("aa");
        e.remove("aa", false).unwrap();
        let other = dir.join("other").to_string_lossy().into_owned();
        e.add("aa".into(), "Show".into(), other).unwrap();
        assert_ne!(e.content_dir("aa"), was);
        drop(e);
        autorun::handle_completions(&engine, &store, &Automation::default());
        let location = move_hist_loaded(&store).records[0].location.clone();
        assert_eq!(location, Some(was.to_string_lossy().into()));
    }
}

#[test]
fn a_running_move_only_puts_off_the_completions_that_need_it() {
    let _alone = alone();
    let (_, engine, store, dest) = move_hist_setup("move-busy");
    let old = engine.lock().unwrap().content_dir("aa");
    let handled = |auto: &Automation| {
        std::thread::scope(|s| {
            let other = pixeltorrent::relocation::move_guard();
            let (send, done) = std::sync::mpsc::channel();
            let (engine, store) = (&engine, &store);
            s.spawn(move || send.send(autorun::handle_completions(engine, store, auto)));
            let done = done.recv_timeout(std::time::Duration::from_secs(10));
            drop(other);
            done.expect("does not wait for the other move")
        })
    };
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let location = || move_hist_loaded(&store).records[0].location.clone();
    assert!(handled(&auto).is_empty());
    assert_eq!(location(), None);
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.iter().any(|n| n.starts_with("moved")), "{notes:?}");
    assert_ne!(engine.lock().unwrap().content_dir("aa"), old);

    // Without a move of its own it is handled at once.
    let (_, engine, store, _) = move_hist_setup("move-other");
    let handled = std::thread::scope(|s| {
        let other = pixeltorrent::relocation::move_guard();
        let (send, done) = std::sync::mpsc::channel();
        let (engine, store) = (&engine, &store);
        s.spawn(move || {
            send.send(autorun::handle_completions(
                engine,
                store,
                &Automation::default(),
            ))
        });
        let done = done.recv_timeout(std::time::Duration::from_secs(10));
        drop(other);
        done
    });
    assert!(handled.expect("does not wait").is_empty());
    assert!(move_hist_loaded(&store).records[0].location.is_some());
}

#[test]
fn a_completion_waits_for_the_move_of_its_own_torrent() {
    let (_, engine, store, dest) = move_hist_setup("move-own");
    let to = dest.to_string_lossy();
    let plan = engine.lock().unwrap().relocate_begin("aa", &to).unwrap();
    let location = || {
        autorun::handle_completions(&engine, &store, &Automation::default());
        move_hist_loaded(&store).records[0].location.clone()
    };
    assert_eq!(location(), None);
    let failed = Err("stopped".to_owned());
    engine.lock().unwrap().relocate_finish(&plan, failed);
    drop(plan);
    assert!(location().is_some());
}

#[test]
fn a_completion_put_off_until_the_app_quit_runs_once_after_a_restart() {
    let _alone = alone();
    for paused in [false, true] {
        let (dir, engine, store, dest) = move_hist_setup("move-quit");
        let out = dir.join("ran.txt");
        let auto = Automation {
            move_enabled: true,
            move_dir: dest.to_string_lossy().into_owned(),
            script_enabled: true,
            script_cmd: format!("echo %N >> \"{}\"", out.display()),
            ..Default::default()
        };
        let other = pixeltorrent::relocation::move_guard();
        assert!(autorun::handle_completions(&engine, &store, &auto).is_empty());
        if paused {
            engine.lock().unwrap().pause("aa").unwrap();
        }
        engine.lock().unwrap().save_all().unwrap();
        drop(other);

        let mut notes = Vec::new();
        for _start in 0..3 {
            let backend = Fake {
                stats: finished_stats(),
                files: vec!["Show/a.mkv".into()],
                torrent: engine.lock().unwrap().backend().torrent.clone(),
                ..Default::default()
            };
            let again = Mutex::new(engine_with(&dir, backend));
            again.lock().unwrap().load_resumes().unwrap();
            for _ in 0..20 {
                again.lock().unwrap().tick_elapsed(1);
                notes.extend(autorun::handle_completions(&again, &store, &auto));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let kept_paused = again.lock().unwrap().jobs()[0].state == JobState::Paused;
            assert_eq!(kept_paused, paused);
            again.lock().unwrap().save_all().unwrap();
        }
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("moved"), "{notes:?}");
        let record = move_hist_loaded(&store).records[0].clone();
        assert_eq!(record.presence(), pixeltorrent::history::Presence::Found);
        assert!(record
            .location
            .unwrap()
            .starts_with(&*dest.to_string_lossy()));
        // The command runs on its own, so give it time to have run twice.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let ran = std::fs::read_to_string(&out).unwrap();
        assert_eq!(ran.lines().count(), 1, "{ran}");
    }
}

#[test]
fn a_seeding_goal_waits_for_a_completion_that_was_put_off() {
    let _alone = alone();
    for remove in [true, false] {
        let (_, engine, store, dest) = move_hist_setup("move-goal");
        let auto = Automation {
            move_enabled: true,
            move_dir: dest.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let state = || engine.lock().unwrap().jobs().first().map(|j| j.state);
        let tick = || engine.lock().unwrap().tick_elapsed(5);
        engine.lock().unwrap().set_seeding(0.0, 1, remove);
        let other = pixeltorrent::relocation::move_guard();
        for _ in 0..3 {
            assert!(autorun::handle_completions(&engine, &store, &auto).is_empty());
            tick();
            assert_eq!(state(), Some(JobState::Done));
        }
        drop(other);
        let notes = autorun::handle_completions(&engine, &store, &auto);
        assert!(notes.iter().any(|n| n.starts_with("moved")), "{notes:?}");
        tick();
        tick();
        assert_eq!(state(), (!remove).then_some(JobState::Paused));
    }
}

#[test]
fn a_finished_episode_goes_into_the_library_from_where_it_was_moved() {
    let _alone = alone();
    let dir = fresh_dir("library");
    let (save, dest, library) = (dir.join("dl"), dir.join("done"), dir.join("library"));
    std::fs::create_dir_all(&library).unwrap();
    let torrent = Arc::new(Mutex::new(None));
    let backend = Fake {
        stats: finished_stats(),
        files: vec!["video.mkv".into()],
        torrent: torrent.clone(),
        ..Default::default()
    };
    let engine = Mutex::new(engine_with(&dir, backend));
    let store = Store::open(&dir).unwrap();
    {
        let mut e = engine.lock().unwrap();
        e.add(
            "aa".into(),
            "Show".into(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
        e.tick_elapsed(1);
        let content = e.content_dir("aa");
        std::fs::create_dir_all(&content).unwrap();
        std::fs::write(content.join("video.mkv"), b"A").unwrap();
        *torrent.lock().unwrap() = Some(make_torrent(&content));
        let library = library.to_string_lossy();
        pixeltorrent::library_folders::choose(&e, &store, true, &library).unwrap();
    }
    let record = pixeltorrent::history::EpisodeRecord {
        series_title: "My Show".into(),
        episode_keys: vec!["S01E02".into()],
        job_id: "aa".into(),
        ..Default::default()
    };
    store
        .transact_episode_history(|h| h.record_download(record))
        .unwrap();
    let auto = Automation {
        move_enabled: true,
        move_dir: dest.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let notes = autorun::handle_completions(&engine, &store, &auto);
    assert!(notes.iter().any(|n| n.starts_with("moved")), "{notes:?}");
    // Once the moved torrent is seeding again.
    engine.lock().unwrap().tick_elapsed(1);
    let notes = autorun::run_library(&engine, &store, &AtomicBool::new(false));
    assert!(
        notes.iter().any(|n| n.starts_with("added 1 episode")),
        "{notes:?}"
    );
    let episode = library.join("My Show/Season 01/My Show - S01E02.mkv");
    assert_eq!(std::fs::read(episode).unwrap(), b"A");
    let content = engine.lock().unwrap().content_dir("aa");
    assert!(content.starts_with(&dest));
    assert_eq!(std::fs::read(content.join("video.mkv")).unwrap(), b"A");
}

#[test]
fn the_library_is_filled_later_and_waits_for_its_folder() {
    let _alone = alone();
    let (dir, engine, store, _) = move_hist_setup("library");
    store
        .transact_episode_history(|history| {
            history.records[0].series_title = "My Show".into();
            true
        })
        .unwrap();
    let library = dir.join("library");
    std::fs::create_dir_all(&library).unwrap();
    let path = library.to_string_lossy().into_owned();
    library_folders::choose(&engine.lock().unwrap(), &store, true, &path).unwrap();
    let pending = || LibraryFolders::load(&store).unwrap().pending;

    autorun::handle_completions(&engine, &store, &Automation::default());
    assert_eq!(pending().len(), 1, "noted, not added yet");
    assert_eq!(std::fs::read_dir(&library).unwrap().count(), 0);

    std::fs::remove_dir(&library).unwrap();
    let waiting = AtomicBool::new(false);
    let notes = autorun::run_library(&engine, &store, &waiting);
    assert!(notes[0].contains("is not there"), "{notes:?}");
    assert!(autorun::run_library(&engine, &store, &waiting).is_empty());
    assert_eq!(pending().len(), 1);

    std::fs::create_dir(&library).unwrap();
    let notes = autorun::run_library(&engine, &store, &waiting);
    assert!(pending().is_empty(), "{notes:?}");
    assert!(library
        .join("My Show/Season 01/My Show - S01E01.mkv")
        .is_file());
}
