mod common;

use common::{engine_with, fresh_dir, make_torrent, pattern, Fake};
use pixeltorrent::commands;
use pixeltorrent::engine::{Engine, JobState};
use pixeltorrent::store::Store;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const ID: &str = "aa";

struct Setup {
    root: PathBuf,
    content: PathBuf,
    engine: Engine<Fake>,
    store: Store,
}

fn setup(tag: &str, paused: bool, max_active: u32) -> Setup {
    let dir = fresh_dir(tag);
    let root = dir.join("dl");
    let content = root.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("f0.bin"), pattern(16384, 1)).unwrap();
    std::fs::write(content.join("f1.bin"), pattern(16384, 2)).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&content))));
    let backend = Fake::with_torrent(torrent.clone(), vec![("f0.bin", 16384), ("f1.bin", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut engine = engine_with(&dir, backend, max_active);
    engine
        .add_import(
            ID.into(),
            "Show".into(),
            root.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            paused,
        )
        .unwrap();
    Setup {
        root,
        content,
        engine,
        store,
    }
}

fn state_of(engine: &Engine<Fake>, id: &str) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .state
}

fn resume_json(store: &Store, id: &str) -> serde_json::Value {
    serde_json::from_slice(&store.load_resume(id).unwrap()).unwrap()
}

#[test]
fn complete_files_need_no_repair() {
    let mut s = setup("recheck-ok", false, 5);
    assert_eq!(state_of(&s.engine, ID), JobState::Active);
    assert_eq!(s.engine.backend().added, vec![1]);

    let outcome = commands::recheck_job(&mut s.engine, ID).unwrap();
    assert!(outcome.complete);
    assert!(!outcome.repaired);
    assert_eq!(outcome.verified_pieces, 2);
    assert_eq!(outcome.missing_pieces, 0);
    assert_eq!(outcome.damaged_pieces, 0);
    assert!(outcome.summary.contains("All 2 pieces verified"));
    assert!(!outcome.summary.contains("Repair started"));
    assert!(s.engine.backend().removed.is_empty());
    assert_eq!(s.engine.backend().added, vec![1]);
}

#[test]
fn damaged_active_job_repairs_and_keeps_settings() {
    let mut s = setup("recheck-damaged", false, 5);
    s.engine
        .set_only_files(ID, HashSet::from([0usize]))
        .unwrap();
    s.engine.set_file_priorities(ID, vec![1, 0]).unwrap();
    commands::set_job_limits(&mut s.engine, ID, "100", "50", "1.5").unwrap();
    s.engine.force_start(ID).unwrap();
    assert!(s.engine.is_forced(ID));

    let mut data = std::fs::read(s.content.join("f0.bin")).unwrap();
    data[10] ^= 0xff;
    std::fs::write(s.content.join("f0.bin"), data).unwrap();

    let outcome = commands::recheck_job(&mut s.engine, ID).unwrap();
    assert!(!outcome.complete);
    assert!(outcome.repaired);
    assert_eq!(outcome.damaged_pieces, 1);
    assert_eq!(outcome.missing_pieces, 0);
    assert!(outcome
        .summary
        .contains("Repair started from existing files."));

    let backend = s.engine.backend();
    assert_eq!(backend.removed, vec![1], "old handle is taken out first");
    assert_eq!(backend.added, vec![1, 2], "re-admitted with a fresh handle");
    let (spec_id, spec) = backend.specs.last().unwrap();
    assert_eq!(spec_id, ID);
    assert_eq!(spec.output_dir, s.root.to_string_lossy());
    assert_eq!(spec.folder, "Show");
    assert_eq!(spec.only_files, Some(vec![0]));
    assert_eq!(spec.file_priorities, Some(vec![1, 0]));
    assert_eq!(backend.overwrite.last().unwrap(), &(ID.to_owned(), true));
    assert_eq!(backend.only_sets.last().unwrap(), &(2, vec![0]));
    assert_eq!(backend.priority_sets.last().unwrap(), &(2, vec![1, 0]));
    assert!(backend.paused.is_empty());

    assert_eq!(state_of(&s.engine, ID), JobState::Active);
    assert!(s.engine.is_forced(ID), "force-start survives the recheck");
    let limits = s.engine.torrent_limits(ID);
    assert_eq!(limits.down_kbps, 100);
    assert_eq!(limits.up_kbps, 50);
    assert_eq!(limits.ratio, 1.5);

    let resume = resume_json(&s.store, ID);
    assert_eq!(resume["only_files"], serde_json::json!([0]));
    assert_eq!(resume["file_priorities"], serde_json::json!([1, 0]));
    assert_eq!(resume["limits"]["down_kbps"], 100);
    assert_eq!(resume["limits"]["up_kbps"], 50);
    assert_eq!(resume["forced"], true);
    assert_eq!(resume["paused"], false);
}

#[test]
fn missing_piece_on_paused_job_repairs_but_stays_paused() {
    let mut s = setup("recheck-paused", true, 5);
    assert_eq!(state_of(&s.engine, ID), JobState::Paused);
    assert!(s.engine.backend().added.is_empty(), "paused add is idle");
    s.engine
        .set_only_files(ID, HashSet::from([0usize]))
        .unwrap();
    s.engine.set_file_priorities(ID, vec![1, 0]).unwrap();
    commands::set_job_limits(&mut s.engine, ID, "80", "40", "2.0").unwrap();
    std::fs::remove_file(s.content.join("f0.bin")).unwrap();

    let outcome = commands::recheck_job(&mut s.engine, ID).unwrap();
    assert!(!outcome.complete);
    assert!(outcome.repaired);
    assert_eq!(outcome.missing_pieces, 1);
    assert_eq!(outcome.damaged_pieces, 0);

    let backend = s.engine.backend();
    assert!(backend.removed.is_empty(), "paused job had no handle");
    assert_eq!(backend.added, vec![1]);
    assert_eq!(backend.paused, vec![1], "new handle is paused again");
    let (_, spec) = backend.specs.last().unwrap();
    assert_eq!(spec.only_files, Some(vec![0]));
    assert_eq!(spec.file_priorities, Some(vec![1, 0]));
    assert_eq!(backend.overwrite.last().unwrap(), &(ID.to_owned(), true));
    assert_eq!(backend.only_sets.last().unwrap(), &(1, vec![0]));
    assert_eq!(backend.priority_sets.last().unwrap(), &(1, vec![1, 0]));

    assert_eq!(state_of(&s.engine, ID), JobState::Paused);
    assert!(!s.engine.is_forced(ID));
    let limits = s.engine.torrent_limits(ID);
    assert_eq!(limits.down_kbps, 80);
    assert_eq!(limits.up_kbps, 40);
    assert_eq!(limits.ratio, 2.0);

    let resume = resume_json(&s.store, ID);
    assert_eq!(resume["paused"], true);
    assert_eq!(resume["only_files"], serde_json::json!([0]));
    assert_eq!(resume["file_priorities"], serde_json::json!([1, 0]));
    assert_eq!(resume["limits"]["down_kbps"], 80);
    assert_eq!(resume["forced"], false);
}

#[test]
fn queued_job_waits_for_a_slot_instead_of_jumping_the_limit() {
    let dir = fresh_dir("recheck-queued");
    let root_a = dir.join("dl-a");
    let content_a = root_a.join("Show");
    std::fs::create_dir_all(&content_a).unwrap();
    std::fs::write(content_a.join("f0.bin"), pattern(16384, 1)).unwrap();
    std::fs::write(content_a.join("f1.bin"), pattern(16384, 2)).unwrap();
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&content_a))));
    let backend = Fake::with_torrent(torrent.clone(), vec![("f0.bin", 16384), ("f1.bin", 16384)]);
    let store = Store::open(&dir).unwrap();
    let mut engine = engine_with(&dir, backend, 1);
    engine
        .add_import(
            "aa".into(),
            "Show".into(),
            root_a.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            false,
        )
        .unwrap();
    assert_eq!(state_of(&engine, "aa"), JobState::Active);

    let root_b = dir.join("dl-b");
    engine
        .add_import(
            "bb".into(),
            "Show".into(),
            root_b.to_string_lossy().into_owned(),
            Some("Show".into()),
            true,
            false,
        )
        .unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert_eq!(engine.backend().added, vec![1], "only job aa runs");
    engine
        .set_only_files("bb", HashSet::from([1usize]))
        .unwrap();
    engine.set_file_priorities("bb", vec![1, 0]).unwrap();

    let outcome = commands::recheck_job(&mut engine, "bb").unwrap();
    assert!(outcome.repaired);
    assert!(!outcome.complete);
    assert_eq!(state_of(&engine, "aa"), JobState::Active);
    assert_eq!(state_of(&engine, "bb"), JobState::Queued);
    assert_eq!(
        engine.backend().added,
        vec![1],
        "queued job must not bypass the active limit"
    );
    assert!(engine.backend().removed.is_empty());

    // Once a slot opens, the stored repair still starts with its selection and
    // priorities.
    engine.pause("aa").unwrap();
    assert_eq!(state_of(&engine, "bb"), JobState::Active);
    assert_eq!(engine.backend().added, vec![1, 2]);
    assert_eq!(
        engine.backend().specs.last().unwrap().1.only_files,
        Some(vec![1])
    );
    assert_eq!(
        engine.backend().specs.last().unwrap().1.file_priorities,
        Some(vec![1, 0])
    );
    assert_eq!(engine.backend().only_sets.last().unwrap(), &(2, vec![1]));
    assert_eq!(
        engine.backend().priority_sets.last().unwrap(),
        &(2, vec![1, 0])
    );
    assert_eq!(
        engine.backend().overwrite.last().unwrap(),
        &("bb".to_owned(), true)
    );

    let resume = resume_json(&store, "bb");
    assert_eq!(resume["only_files"], serde_json::json!([1]));
    assert_eq!(resume["paused"], false);
}
