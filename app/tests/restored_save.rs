//! Changes to a job restored without a backend handle must reach disk.

mod common;

use common::{engine_with, fresh_dir, Fake};
use pixeltorrent::engine::{Engine, JobState, TorrentLimits};
use std::path::Path;

/// "aa" saved as paused (or queued behind a full queue), then restored by a
/// backend that knows nothing about it.
fn restored(dir: &Path, pause: bool) -> Engine<Fake> {
    let mut engine = engine_with(dir, Fake::default(), 1);
    engine.add("bb".into(), "b".into(), String::new()).unwrap();
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    if pause {
        engine.pause("aa").unwrap();
    }
    engine.save_all().unwrap();
    reload(dir)
}

/// Load what is on disk, as after a kill: nothing is saved first.
fn reload(dir: &Path) -> Engine<Fake> {
    let backend = Fake {
        no_source: true,
        ..Default::default()
    };
    let mut engine = engine_with(dir, backend, 1);
    engine.load_resumes().unwrap();
    engine
}

fn state(engine: &Engine<Fake>) -> JobState {
    engine
        .jobs()
        .into_iter()
        .find(|j| j.id == "aa")
        .unwrap()
        .state
}

#[test]
fn resume_of_a_restored_paused_job_is_saved_at_once() {
    let dir = fresh_dir("restored-resume");
    restored(&dir, true).resume("aa").unwrap();
    assert_eq!(state(&reload(&dir)), JobState::Queued);
}

#[test]
fn force_start_of_a_restored_paused_job_is_saved_at_once() {
    let dir = fresh_dir("restored-force");
    restored(&dir, true).force_start("aa").unwrap();
    let engine = reload(&dir);
    assert!(engine.is_forced("aa"));
    assert_ne!(state(&engine), JobState::Paused);
}

#[test]
fn pause_of_a_restored_queued_job_is_saved_at_once() {
    let dir = fresh_dir("restored-pause");
    restored(&dir, false).pause("aa").unwrap();
    assert_eq!(state(&reload(&dir)), JobState::Paused);
}

#[test]
fn limits_of_a_restored_job_are_saved_at_once() {
    let dir = fresh_dir("restored-limits");
    let limits = TorrentLimits {
        down_kbps: 7,
        ..Default::default()
    };
    restored(&dir, true)
        .set_torrent_limits("aa", limits)
        .unwrap();
    assert_eq!(reload(&dir).torrent_limits("aa"), limits);
}
