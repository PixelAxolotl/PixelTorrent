mod common;

use common::{engine_with, fresh_dir, make_torrent, pattern, Fake};
use pixeltorrent::commands::{self, LocationMode};
use pixeltorrent::engine::{Engine, JobState};
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const ID: &str = "aa";

struct Setup {
    old_root: PathBuf,
    new_root: PathBuf,
    old_content: PathBuf,
    new_content: PathBuf,
    f0: Vec<u8>,
    f1: Vec<u8>,
    engine: Mutex<Engine<Fake>>,
    store: Store,
}

fn setup(tag: &str) -> Setup {
    let dir = fresh_dir(tag);
    let old_root = dir.join("old");
    let new_root = dir.join("new");
    let old_content = old_root.join("Show");
    let new_content = new_root.join("Show");
    std::fs::create_dir_all(&old_content).unwrap();
    let f0 = pattern(16384, 1);
    let f1 = pattern(16384, 2);
    std::fs::write(old_content.join("f0.bin"), &f0).unwrap();
    std::fs::write(old_content.join("f1.bin"), &f1).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&old_content))));
    let backend = Fake::with_torrent(torrent, vec![("f0.bin", 16384), ("f1.bin", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add_import(
            ID.into(),
            "Show".into(),
            old_root.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            false,
        )
        .unwrap();
    Setup {
        old_root,
        new_root,
        old_content,
        new_content,
        f0,
        f1,
        engine: Mutex::new(engine),
        store,
    }
}

fn job_state(engine: &Engine<Fake>) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == ID)
        .unwrap()
        .state
}

fn save_dir(engine: &Engine<Fake>) -> String {
    engine.details(ID).unwrap().save_dir
}

fn dir_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn move_copies_selected_files_verifies_commits_and_cleans_only_copies() {
    let s = setup("loc-move");
    {
        let mut engine = s.engine.lock().unwrap();
        engine.set_only_files(ID, HashSet::from([0usize])).unwrap();
    }
    let outcome = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::Move,
    )
    .unwrap();
    assert_eq!(outcome.copied_files, 1);
    assert_eq!(outcome.new_dir, dir_str(&s.new_root));
    assert!(outcome.message.contains("Moved to"));

    // Selected file moved; unselected file stayed behind and old root kept.
    assert_eq!(std::fs::read(s.new_content.join("f0.bin")).unwrap(), s.f0);
    assert!(!s.new_content.join("f1.bin").exists());
    assert!(!s.old_content.join("f0.bin").exists());
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.new_root));
    assert_eq!(
        engine.details(ID).unwrap().content_dir,
        dir_str(&s.new_content)
    );
    let backend = engine.backend();
    assert_eq!(backend.removed, vec![1]);
    assert_eq!(backend.added, vec![1, 2]);
    let (_, spec) = backend.specs.last().unwrap();
    assert_eq!(spec.output_dir, dir_str(&s.new_root));
    assert_eq!(spec.folder, "Show");
    assert_eq!(spec.only_files, Some(vec![0]));
    assert_eq!(backend.overwrite.last().unwrap(), &(ID.to_owned(), true));
    assert_eq!(backend.only_sets.last().unwrap(), &(2, vec![0]));
    assert_eq!(
        backend.output_dirs.last().unwrap(),
        &(ID.to_owned(), dir_str(&s.new_root))
    );
    let resume: serde_json::Value =
        serde_json::from_slice(&s.store.load_resume(ID).unwrap()).unwrap();
    assert_eq!(resume["output_dir"], dir_str(&s.new_root));
    assert_eq!(resume["only_files"], serde_json::json!([0]));
    assert_eq!(resume["paused"], false);
}

#[test]
fn collision_is_rejected_before_touching_the_job_or_files() {
    let s = setup("loc-collision");
    std::fs::create_dir_all(&s.new_content).unwrap();
    std::fs::write(s.new_content.join("f0.bin"), b"existing").unwrap();

    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::Move,
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_location");
    assert!(
        err.message.contains("destination already contains"),
        "{}",
        err.message
    );
    assert_eq!(
        std::fs::read(s.new_content.join("f0.bin")).unwrap(),
        b"existing"
    );
    assert!(!s.new_content.join("f1.bin").exists());
    assert_eq!(std::fs::read(s.old_content.join("f0.bin")).unwrap(), s.f0);
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.old_root));
    assert!(engine.backend().removed.is_empty());
    assert_eq!(engine.backend().added, vec![1]);
}

#[test]
fn overlapping_destination_is_rejected() {
    let s = setup("loc-overlap");
    let nested = s.old_content.join("nested");
    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&nested),
        LocationMode::Move,
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_location");
    assert!(err.message.contains("overlaps"), "{}", err.message);
    assert_eq!(std::fs::read(s.old_content.join("f0.bin")).unwrap(), s.f0);
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    assert!(!nested.exists());
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.old_root));
    assert!(engine.backend().removed.is_empty());
    assert_eq!(engine.backend().added, vec![1]);
}

#[test]
fn missing_source_rolls_back_destination_and_keeps_originals() {
    let s = setup("loc-missing");
    std::fs::remove_file(s.old_content.join("f1.bin")).unwrap();

    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::Move,
    )
    .unwrap_err();
    assert_eq!(err.code, "move_failed");
    assert!(
        err.message.contains("source file is missing"),
        "{}",
        err.message
    );
    // f0 was copied before f1 failed; the staged copy and created folders
    // were rolled back. The original f0 is untouched.
    assert!(
        !s.new_root.exists(),
        "staged destination must be rolled back"
    );
    assert_eq!(std::fs::read(s.old_content.join("f0.bin")).unwrap(), s.f0);
    assert!(!s.old_content.join("f1.bin").exists());
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.old_root));
    assert_eq!(engine.backend().removed, vec![1]);
    assert_eq!(engine.backend().added, vec![1, 2]);
    assert_eq!(
        engine.backend().overwrite.last().unwrap(),
        &(ID.to_owned(), true)
    );
    assert_eq!(
        engine.backend().specs.last().unwrap().1.output_dir,
        dir_str(&s.old_root)
    );
}

#[test]
fn damaged_source_fails_verification_and_keeps_originals() {
    let s = setup("loc-damaged");
    let mut corrupted = s.f0.clone();
    corrupted[10] ^= 0xff;
    std::fs::write(s.old_content.join("f0.bin"), &corrupted).unwrap();

    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::Move,
    )
    .unwrap_err();
    assert_eq!(err.code, "move_failed");
    assert!(
        err.message.contains("destination verification failed"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("Original files were kept"),
        "{}",
        err.message
    );
    assert!(
        !s.new_root.exists(),
        "copied destination must be rolled back"
    );
    assert_eq!(
        std::fs::read(s.old_content.join("f0.bin")).unwrap(),
        corrupted
    );
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.old_root));
    assert_eq!(engine.backend().removed, vec![1]);
    assert_eq!(engine.backend().added, vec![1, 2]);
}

#[test]
fn point_to_existing_complete_files_keeps_the_old_location_untouched() {
    let s = setup("loc-existing");
    std::fs::create_dir_all(&s.new_content).unwrap();
    std::fs::write(s.new_content.join("f0.bin"), &s.f0).unwrap();
    std::fs::write(s.new_content.join("f1.bin"), &s.f1).unwrap();

    let outcome = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::AlreadyThere,
    )
    .unwrap();
    assert_eq!(outcome.copied_files, 0);
    assert_eq!(outcome.new_dir, dir_str(&s.new_root));
    assert!(outcome.message.contains("existing files"));

    // New location is used; old files were not moved or deleted.
    assert_eq!(std::fs::read(s.new_content.join("f0.bin")).unwrap(), s.f0);
    assert_eq!(std::fs::read(s.new_content.join("f1.bin")).unwrap(), s.f1);
    assert_eq!(std::fs::read(s.old_content.join("f0.bin")).unwrap(), s.f0);
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    assert!(s.store.load_relocation_journal().unwrap().is_none());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Active);
    assert_eq!(save_dir(&engine), dir_str(&s.new_root));
    assert_eq!(
        engine.details(ID).unwrap().content_dir,
        dir_str(&s.new_content)
    );
    let backend = engine.backend();
    assert_eq!(backend.removed, vec![1]);
    assert_eq!(backend.added, vec![1, 2]);
    assert_eq!(
        backend.specs.last().unwrap().1.output_dir,
        dir_str(&s.new_root)
    );
    assert_eq!(backend.overwrite.last().unwrap(), &(ID.to_owned(), true));
}

#[test]
fn point_to_existing_rejects_incomplete_destination_and_same_folder() {
    let s = setup("loc-existing-bad");
    std::fs::create_dir_all(&s.new_content).unwrap();
    std::fs::write(s.new_content.join("f0.bin"), &s.f0).unwrap();

    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::AlreadyThere,
    )
    .unwrap_err();
    assert_eq!(err.code, "verify_fail");
    assert!(err.message.contains("not complete"), "{}", err.message);
    assert!(
        err.message.contains("current location was kept"),
        "{}",
        err.message
    );
    assert_eq!(std::fs::read(s.old_content.join("f0.bin")).unwrap(), s.f0);
    assert_eq!(std::fs::read(s.old_content.join("f1.bin")).unwrap(), s.f1);
    {
        let engine = s.engine.lock().unwrap();
        assert_eq!(job_state(&engine), JobState::Active);
        assert_eq!(save_dir(&engine), dir_str(&s.old_root));
        assert!(engine.backend().removed.is_empty());
        assert_eq!(engine.backend().added, vec![1]);
    }

    let err = commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.old_root),
        LocationMode::AlreadyThere,
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_location");
    assert!(
        err.message.contains("already in that folder"),
        "{}",
        err.message
    );

    let err =
        commands::set_location(&s.engine, &s.store, ID, "  ", LocationMode::Move).unwrap_err();
    assert_eq!(err.code, "bad_location");
    assert!(
        err.message.contains("choose a destination folder"),
        "{}",
        err.message
    );

    let engine = s.engine.lock().unwrap();
    assert_eq!(save_dir(&engine), dir_str(&s.old_root));
    assert!(engine.backend().removed.is_empty());
    assert_eq!(engine.backend().added, vec![1]);
}

#[test]
fn paused_job_stays_paused_after_a_move() {
    let s = setup("loc-paused");
    {
        let mut engine = s.engine.lock().unwrap();
        engine.pause(ID).unwrap();
        assert_eq!(job_state(&engine), JobState::Paused);
    }
    commands::set_location(
        &s.engine,
        &s.store,
        ID,
        &dir_str(&s.new_root),
        LocationMode::Move,
    )
    .unwrap();
    assert_eq!(std::fs::read(s.new_content.join("f0.bin")).unwrap(), s.f0);
    assert!(!s.old_content.join("f0.bin").exists());

    let engine = s.engine.lock().unwrap();
    assert_eq!(job_state(&engine), JobState::Paused);
    assert_eq!(save_dir(&engine), dir_str(&s.new_root));
    assert_eq!(
        engine.backend().added,
        vec![1],
        "a paused job must not be re-admitted by the move"
    );
    let resume: serde_json::Value =
        serde_json::from_slice(&s.store.load_resume(ID).unwrap()).unwrap();
    assert_eq!(resume["output_dir"], dir_str(&s.new_root));
    assert_eq!(resume["paused"], true);
}

#[test]
fn single_file_torrent_can_move_into_a_subfolder_of_its_current_folder() {
    let dir = fresh_dir("loc-single");
    let old_root = dir.join("Downloads");
    let new_root = old_root.join("Completed");
    std::fs::create_dir_all(&old_root).unwrap();
    let data = pattern(16384, 77);
    let file = old_root.join("Solo.mkv");
    std::fs::write(&file, &data).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&file))));
    let backend = Fake::with_torrent(torrent, vec![("Solo.mkv", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut engine = engine_with(&dir, backend, 5);
    engine
        .add_import(
            ID.into(),
            "Solo.mkv".into(),
            dir_str(&old_root),
            Some(".".into()),
            true,
            false,
        )
        .unwrap();
    let engine = Mutex::new(engine);

    let outcome =
        commands::set_location(&engine, &store, ID, &dir_str(&new_root), LocationMode::Move)
            .unwrap();
    assert_eq!(outcome.copied_files, 1);
    assert_eq!(std::fs::read(new_root.join("Solo.mkv")).unwrap(), data);
    assert!(!file.exists());
    assert!(old_root.exists(), "the old parent folder is kept");
    let engine = engine.lock().unwrap();
    assert_eq!(save_dir(&engine), dir_str(&new_root));
    assert_eq!(engine.details(ID).unwrap().content_dir, dir_str(&new_root));
    assert!(store.load_relocation_journal().unwrap().is_none());
}
