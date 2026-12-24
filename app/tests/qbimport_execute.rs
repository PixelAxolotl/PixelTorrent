#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    qb_folder_override, qb_import_execute, qb_import_preview, qb_selection, resolve_qb_backup_dir,
};
use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, RememberSource, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::{Settings, Store};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_root() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-qbexec-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

struct Guard {
    root: PathBuf,
}

impl Guard {
    fn new() -> Self {
        Self { root: fresh_root() }
    }

    fn backup(&self) -> PathBuf {
        let d = self.root.join("BT_backup");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn data(&self) -> PathBuf {
        let d = self.root.join("data");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn store(&self) -> Store {
        Store::open(self.root.join("store")).unwrap()
    }

    fn store_with_save(&self, save: &str) -> Store {
        let store = self.store();
        store
            .save_settings(&Settings {
                save_path: save.to_owned(),
                ..Default::default()
            })
            .unwrap();
        store
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct FakeBackend {
    next: usize,
    pub specs: Mutex<Vec<(String, AddSpec)>>,
    pub overwrite: Mutex<HashSet<String>>,
    pub sources: Mutex<HashMap<String, Vec<u8>>>,
    pub output_dirs: Mutex<HashMap<String, String>>,
    pub restored: Mutex<Vec<String>>,
}

impl Backend for FakeBackend {
    type Handle = usize;

    fn configure_add(&mut self, infohash: &str, spec: &AddSpec) {
        self.specs
            .lock()
            .unwrap()
            .push((infohash.to_owned(), spec.clone()));
    }

    fn set_import_overwrite(&mut self, infohash: &str, overwrite: bool) {
        let mut flags = self.overwrite.lock().unwrap();
        if overwrite {
            flags.insert(infohash.to_owned());
        } else {
            flags.remove(infohash);
        }
    }

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let h = self.next;
        self.next += 1;
        Ok(h)
    }

    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.restored.lock().unwrap().push(infohash.to_owned());
        self.add_torrent(infohash)
    }

    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}

    fn set_output_dir(&mut self, infohash: &str, dir: String) {
        self.output_dirs
            .lock()
            .unwrap()
            .insert(infohash.to_owned(), dir);
    }

    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources
            .lock()
            .unwrap()
            .get(infohash)
            .cloned()
            .map(|bytes| {
                serde_json::to_vec(&pixeltorrent::peersession::Source::TorrentBytes { bytes })
                    .unwrap()
            })
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        None
    }

    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_only_files(&mut self, _handle: &usize, _only: &HashSet<usize>) {}

    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }
}

impl pixeltorrent::engine::RememberSource for FakeBackend {
    fn remember_torrent_bytes(&self, infohash: &str, bytes: Vec<u8>) {
        self.sources
            .lock()
            .unwrap()
            .insert(infohash.to_owned(), bytes);
    }
}

fn engine_in(store: Store) -> Engine<FakeBackend> {
    Engine::new(
        FakeBackend::default(),
        store,
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    )
}

// Tiny bencode writer so fixtures never hand-count byte lengths.
fn enc_bytes(s: &[u8]) -> Vec<u8> {
    let mut out = format!("{}:", s.len()).into_bytes();
    out.extend_from_slice(s);
    out
}

fn enc_int(i: i64) -> Vec<u8> {
    format!("i{i}e").into_bytes()
}

fn enc_dict(pairs: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![b'd'];
    for (k, v) in pairs {
        out.extend_from_slice(&enc_bytes(k.as_bytes()));
        out.extend_from_slice(v);
    }
    out.push(b'e');
    out
}

fn enc_str_val(s: &str) -> Vec<u8> {
    enc_bytes(s.as_bytes())
}

fn single_info(name: &str, len: u64) -> Vec<u8> {
    enc_dict(&[
        ("length", enc_int(len as i64)),
        ("name", enc_str_val(name)),
        ("piece length", enc_int(16384)),
        ("pieces", enc_bytes(&[0u8; 20])),
    ])
}

fn multi_info(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
    let mut enc_files = Vec::new();
    for (parts, len) in files {
        let mut path = vec![b'l'];
        for p in *parts {
            path.extend_from_slice(&enc_bytes(p.as_bytes()));
        }
        path.push(b'e');
        enc_files.push(enc_dict(&[
            ("length", enc_int(*len as i64)),
            ("path", path),
        ]));
    }
    enc_dict(&[
        ("files", {
            let mut out = vec![b'l'];
            for f in &enc_files {
                out.extend_from_slice(f);
            }
            out.push(b'e');
            out
        }),
        ("name", enc_str_val(name)),
        ("piece length", enc_int(16384)),
        ("pieces", enc_bytes(&[0u8; 20])),
    ])
}

fn torrent_bytes(info: Vec<u8>) -> Vec<u8> {
    enc_dict(&[
        ("announce", enc_str_val("http://example.com/announce")),
        ("info", info),
    ])
}

fn fastresume_bytes(save_path: &str, paused: bool) -> Vec<u8> {
    enc_dict(&[
        ("paused", enc_int(i64::from(paused))),
        ("qBt-category", enc_str_val("music")),
        ("qBt-tags", enc_str_val("keep")),
        ("save_path", enc_str_val(save_path)),
    ])
}

fn infohash_of(torrent: &[u8]) -> String {
    librqbit::torrent_from_bytes(torrent)
        .unwrap()
        .info_hash
        .as_string()
}

fn write_torrent(backup: &std::path::Path, stem: &str, torrent: &[u8]) -> PathBuf {
    let p = backup.join(format!("{stem}.torrent"));
    std::fs::write(&p, torrent).unwrap();
    p
}

fn job_state<B: Backend>(engine: &Engine<B>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .expect("job present")
        .state
}

#[test]
fn preview_reports_entries_and_missing_data() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let store = g.store_with_save(&data.to_string_lossy());

    let torrent = torrent_bytes(single_info("ghost.bin", 9));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);

    let engine = engine_in(g.store());
    let rows = qb_import_preview(&engine, &store, &backup.to_string_lossy()).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(row.error.is_none());
    assert_eq!(row.info_hash, hash);
    assert_eq!(row.name, "ghost.bin");
    assert!(!row.already_added);
    assert!(!row.paused);
    assert_eq!(row.total_files, 1);
    assert_eq!(row.missing_files, 1);
    assert!(row.issues.iter().any(|i| i.text.contains("no .fastresume")));
    assert!(row.issues.iter().any(|i| i.text.contains("missing")));
    assert!(row.issues.iter().any(|i| i.warning));
}

#[test]
fn preview_marks_corrupt_torrent_per_row() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let store = g.store_with_save(&data.to_string_lossy());

    std::fs::write(backup.join("broken.torrent"), b"this is not bencode").unwrap();
    let good = torrent_bytes(single_info("ok.bin", 1));
    let hash = infohash_of(&good);
    write_torrent(&backup, &hash, &good);
    std::fs::write(data.join("ok.bin"), b"q").unwrap();

    let engine = engine_in(g.store());
    let mut rows = qb_import_preview(&engine, &store, &backup.to_string_lossy()).unwrap();
    assert_eq!(rows.len(), 2);
    rows.sort_by(|a, b| a.torrent_path.cmp(&b.torrent_path));
    let broken = rows
        .iter()
        .find(|r| r.torrent_path.ends_with("broken.torrent"))
        .expect("broken row present");
    assert!(broken.error.is_some(), "corrupt row carries the error");
    assert!(broken.info_hash.is_empty());
    let good = rows.iter().find(|r| r.info_hash == hash).expect("good row");
    assert!(good.error.is_none());
}

#[test]
fn preview_resolves_qb_parent_dir() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let store = g.store_with_save(&data.to_string_lossy());

    let torrent = torrent_bytes(single_info("p.bin", 1));
    write_torrent(&backup, "alpha", &torrent);

    // Passing the qB data root (which contains BT_backup) finds the torrents.
    assert_eq!(
        resolve_qb_backup_dir(&g.root.to_string_lossy()),
        backup,
        "parent dir resolves into BT_backup"
    );
    let engine = engine_in(g.store());
    let rows = qb_import_preview(&engine, &store, &g.root.to_string_lossy()).unwrap();
    assert_eq!(rows.len(), 1);
}

#[test]
fn execute_adds_with_overwrite_and_engine_layout() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let torrent = torrent_bytes(multi_info(
        "pack",
        &[(&["sub", "a.bin"], 3), (&["b.bin"], 4)],
    ));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&save, false),
    )
    .unwrap();
    std::fs::create_dir_all(data.join("pack").join("sub")).unwrap();
    std::fs::write(data.join("pack").join("sub").join("a.bin"), b"abc").unwrap();
    std::fs::write(data.join("pack").join("b.bin"), b"abcd").unwrap();

    let mut engine = engine_in(g.store());
    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!(summary.added, 1);
    assert_eq!((summary.skipped, summary.failed), (0, 0));
    assert!(summary.problems.is_empty());

    let specs = engine.backend().specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].0, hash);
    // Content root matched the engine folder layout, so no override.
    assert_eq!(specs[0].1.folder, "pack");
    assert_eq!(specs[0].1.output_dir, save);
    assert!(
        engine.backend().overwrite.lock().unwrap().contains(&hash),
        "import add passes overwrite"
    );
    assert!(
        engine.backend().sources.lock().unwrap().contains_key(&hash),
        "torrent bytes remembered for admission"
    );
}

#[test]
fn execute_flat_layout_uses_dot_folder() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let torrent = torrent_bytes(single_info("hello.txt", 5));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&save, false),
    )
    .unwrap();
    std::fs::write(data.join("hello.txt"), b"12345").unwrap();

    let mut engine = engine_in(g.store());
    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!(summary.added, 1);

    let specs = engine.backend().specs.lock().unwrap();
    assert_eq!(specs[0].1.folder, ".");
    assert_eq!(specs[0].1.output_dir, save);
    assert!(engine.backend().overwrite.lock().unwrap().contains(&hash));
}

#[test]
fn execute_name_mismatch_folder_override() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    // A name longer than 120 chars is truncated by the engine default, so the
    // qB folder on disk differs and the plan must carry an explicit override.
    let long_name = "a".repeat(130);
    let torrent = torrent_bytes(multi_info(&long_name, &[(&["vid.mkv"], 2)]));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&save, false),
    )
    .unwrap();
    std::fs::create_dir_all(data.join(&long_name)).unwrap();
    std::fs::write(data.join(&long_name).join("vid.mkv"), b"ab").unwrap();

    let mut engine = engine_in(g.store());
    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!(summary.added, 1);

    let specs = engine.backend().specs.lock().unwrap();
    assert_eq!(
        specs[0].1.folder, long_name,
        "non-default qB folder rides along as an override"
    );
}

#[test]
fn execute_skips_existing_and_intrascan_duplicates() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let dup = torrent_bytes(single_info("dup.bin", 1));
    let dup_hash = infohash_of(&dup);
    // Same bytes under two filenames: second scan hit is a duplicate.
    write_torrent(&backup, &dup_hash, &dup);
    write_torrent(&backup, "copy-of-dup", &dup);
    let fresh = torrent_bytes(single_info("fresh.bin", 1));
    write_torrent(&backup, "fresh", &fresh);

    let mut engine = engine_in(g.store());
    // Pretend the dup torrent is already in the engine.
    engine
        .backend()
        .remember_torrent_bytes(&dup_hash, dup.clone());
    engine
        .add(dup_hash.clone(), "dup.bin".to_owned(), save.clone())
        .unwrap();
    assert_eq!(engine.backend().specs.lock().unwrap().len(), 1);

    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!(summary.added, 1, "only the fresh torrent is added");
    assert_eq!(summary.skipped, 2, "engine dup + in-scan dup skipped");
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.problems.len(), 2);
}

#[test]
fn execute_counts_corrupt_torrent_as_failed() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let store = g.store_with_save(&data.to_string_lossy());

    std::fs::write(backup.join("broken.torrent"), b"junk").unwrap();
    let good = torrent_bytes(single_info("ok.bin", 1));
    let hash = infohash_of(&good);
    write_torrent(&backup, &hash, &good);

    let mut engine = engine_in(g.store());
    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!((summary.added, summary.failed), (1, 1));
    assert_eq!(summary.skipped, 0);
    assert_eq!(summary.problems.len(), 1);
    assert!(summary.problems[0].contains("broken.torrent"));
}

#[test]
fn execute_selected_filters_plans() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let store = g.store_with_save(&data.to_string_lossy());

    let first = torrent_bytes(single_info("one.bin", 1));
    let first_hash = infohash_of(&first);
    write_torrent(&backup, "one", &first);
    let second = torrent_bytes(single_info("two.bin", 1));
    write_torrent(&backup, "two", &second);

    let mut engine = engine_in(g.store());
    let summary = qb_import_execute(
        &mut engine,
        &store,
        &backup.to_string_lossy(),
        Some(std::slice::from_ref(&first_hash)),
        true,
    )
    .unwrap();
    assert_eq!((summary.added, summary.skipped, summary.failed), (1, 0, 0));
    assert!(engine.jobs().iter().any(|j| j.id == first_hash));
    assert_eq!(engine.jobs().len(), 1);

    // Unknown hashes select nothing and fail nothing.
    let mut engine = engine_in(g.store());
    let summary = qb_import_execute(
        &mut engine,
        &store,
        &backup.to_string_lossy(),
        Some(&["0".repeat(40)]),
        true,
    )
    .unwrap();
    assert_eq!((summary.added, summary.skipped, summary.failed), (0, 0, 0));
}

#[test]
fn execute_paused_import_keeps_overwrite_on_resume() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let torrent = torrent_bytes(single_info("late.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&save, true),
    )
    .unwrap();

    let mut engine = engine_in(g.store());
    let summary =
        qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    assert_eq!(summary.added, 1);
    assert_eq!(job_state(&engine, &hash), JobState::Paused);
    // Paused adds never touch the backend before admission.
    assert!(engine.backend().specs.lock().unwrap().is_empty());

    engine.resume(&hash).unwrap();
    assert_eq!(job_state(&engine, &hash), JobState::Active);
    let specs = engine.backend().specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].0, hash);
    assert!(
        engine.backend().overwrite.lock().unwrap().contains(&hash),
        "overwrite survives paused admission"
    );
}

// One-file torrent whose data is complete, so its preview row is clean.
fn clean_import(g: &Guard, save: &str) -> String {
    let torrent = torrent_bytes(single_info("gone.bin", 3));
    let hash = infohash_of(&torrent);
    write_torrent(&g.backup(), &hash, &torrent);
    std::fs::write(
        g.backup().join(format!("{hash}.fastresume")),
        fastresume_bytes(save, false),
    )
    .unwrap();
    std::fs::write(g.data().join("gone.bin"), b"abc").unwrap();
    hash
}

#[test]
fn execute_skips_plan_that_went_incomplete_after_preview() {
    let g = Guard::new();
    let save = g.data().to_string_lossy().into_owned();
    let store = g.store_with_save(&save);
    let backup = g.backup().to_string_lossy().into_owned();
    let hash = clean_import(&g, &save);

    let rows = qb_import_preview(&engine_in(g.store()), &store, &backup).unwrap();
    let selected = qb_selection(&rows, false);
    assert_eq!(
        selected,
        vec![hash.clone()],
        "clean plan is selected at preview"
    );

    std::fs::remove_file(g.data().join("gone.bin")).unwrap();
    let mut engine = engine_in(g.store());
    let summary = qb_import_execute(&mut engine, &store, &backup, Some(&selected), false).unwrap();
    assert_eq!((summary.added, summary.skipped, summary.failed), (0, 1, 0));
    assert_eq!(
        summary.problems,
        [format!("{hash}: skipped, files changed since preview")]
    );
    assert!(engine.jobs().is_empty());
    assert!(engine.backend().specs.lock().unwrap().is_empty());
}

#[test]
fn execute_imports_incomplete_plan_when_included() {
    let g = Guard::new();
    let save = g.data().to_string_lossy().into_owned();
    let store = g.store_with_save(&save);
    let backup = g.backup().to_string_lossy().into_owned();
    let hash = clean_import(&g, &save);

    let rows = qb_import_preview(&engine_in(g.store()), &store, &backup).unwrap();
    let selected = qb_selection(&rows, true);

    std::fs::write(g.data().join("gone.bin"), b"a").unwrap();
    let mut engine = engine_in(g.store());
    let summary = qb_import_execute(&mut engine, &store, &backup, Some(&selected), true).unwrap();
    assert_eq!((summary.added, summary.skipped, summary.failed), (1, 0, 0));
    assert!(engine.jobs().iter().any(|j| j.id == hash));
}

#[test]
fn folder_override_persists_through_resume_files() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let torrent = torrent_bytes(single_info("flat.bin", 3));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&save, false),
    )
    .unwrap();
    std::fs::write(data.join("flat.bin"), b"abc").unwrap();

    let mut engine = engine_in(g.store());
    qb_import_execute(&mut engine, &store, &backup.to_string_lossy(), None, true).unwrap();
    engine.save_all().unwrap();

    // The resume file carries the "." folder override.
    let resume_path = g
        .root
        .join("store")
        .join("resumes")
        .join(format!("{hash}.json"));
    let raw = std::fs::read(&resume_path).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(value.get("folder").and_then(|v| v.as_str()), Some("."));

    // A restart restores the override: the re-admitted spec still says ".".
    let mut fresh = engine_in(g.store());
    let warnings = fresh.load_resumes().unwrap();
    assert!(warnings.is_empty());
    let specs = fresh.backend().specs.lock().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].0, hash);
    assert_eq!(specs[0].1.folder, ".");
    assert_eq!(specs[0].1.output_dir, save);
    assert!(fresh.backend().restored.lock().unwrap().contains(&hash));
}

#[test]
fn preview_marks_already_added() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();
    let store = g.store_with_save(&save);

    let torrent = torrent_bytes(single_info("seen.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent(&backup, &hash, &torrent);

    let mut engine = engine_in(g.store());
    engine
        .backend()
        .remember_torrent_bytes(&hash, torrent.clone());
    engine
        .add(hash.clone(), "seen.bin".to_owned(), save)
        .unwrap();

    let rows = qb_import_preview(&engine, &store, &backup.to_string_lossy()).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].already_added);
}

#[test]
fn folder_override_mapping_cases() {
    // Direct unit checks of the save_path -> content_root mapping.
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();
    let save = data.to_string_lossy().into_owned();

    // Flat single-file layout maps to ".".
    let flat = torrent_bytes(single_info("f.bin", 1));
    write_torrent(&backup, "flat", &flat);
    std::fs::write(data.join("f.bin"), b"x").unwrap();
    // Matching subfolder layout maps to None (engine default).
    let pack = torrent_bytes(multi_info("pack", &[(&["a.bin"], 1)]));
    write_torrent(&backup, "pack", &pack);
    std::fs::create_dir_all(data.join("pack")).unwrap();
    std::fs::write(data.join("pack").join("a.bin"), b"x").unwrap();

    let entries = pixeltorrent::qbimport::scan_backup_dir(&backup, &save).unwrap();
    assert_eq!(entries.len(), 2);
    for entry in &entries {
        let plan = entry.result.as_ref().unwrap();
        if plan.name == "f.bin" {
            assert_eq!(qb_folder_override(plan), Some(".".to_owned()));
        } else {
            assert_eq!(qb_folder_override(plan), None);
        }
    }
}
