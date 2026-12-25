//! Accent colours, the after-download watch and taskbar progress.

use pixeltorrent::appearance::{accent, portal_dark, ACCENTS};
use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::power::{downloading, AfterAction, QueueState, QueueWatch};
use pixeltorrent::taskbar::{progress, Progress};

fn job(id: &str, state: JobState, percent: f32) -> Job {
    Job {
        id: id.to_owned(),
        name: id.to_owned(),
        size_bytes: 1000,
        progress: percent,
        down_speed: 0,
        up_speed: 0,
        peers: 0,
        eta_secs: None,
        state,
        error: None,
        uploaded_total: 0,
        downloaded_bytes: 0,
        fetched_bytes: 0,
        ratio: 0.0,
        added_at: 0,
        stalled: None,
        priority: Default::default(),
    }
}

fn contrast(a: u32, b: u32) -> f64 {
    let luminance = |rgb: u32| {
        let [_, r, g, b] = rgb.to_be_bytes();
        let part = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b)
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[test]
fn every_accent_keeps_its_text_readable_in_both_themes() {
    for a in &ACCENTS {
        for fill in [a.base, a.hover, a.pressed] {
            assert!(contrast(fill, 0x17191f) >= 4.5, "{} button", a.key);
        }
        for surface in [0xe7e9e4, 0xf4f5f2, a.selected_light] {
            assert!(contrast(a.text_light, surface) >= 4.5, "{} light", a.key);
        }
        for surface in [0x14161b, 0x1d2027, a.selected_dark] {
            assert!(contrast(a.text_dark, surface) >= 4.5, "{} dark", a.key);
        }
    }
    assert_eq!(accent("").key, "pink");
    assert_eq!(accent("blue").key, "blue");
}

#[test]
fn the_portal_answer_is_read() {
    assert_eq!(portal_dark("(<<uint32 1>>,)"), Some(true));
    assert_eq!(portal_dark("(<<uint32 2>>,)"), Some(false));
    assert_eq!(portal_dark("(<<uint32 0>>,)"), None);
    assert_eq!(portal_dark("error"), None);
}

#[test]
fn finishing_is_reported_once_after_the_last_download() {
    let mut watch = QueueWatch::default();
    let idle = [job("old", JobState::Done, 100.0)];
    assert_eq!(watch.observe(&idle), QueueState::Idle);
    let both = [
        job("a", JobState::Active, 50.0),
        job("b", JobState::Queued, 0.0),
    ];
    assert_eq!(watch.observe(&both), QueueState::Busy);
    let one = [
        job("a", JobState::Done, 100.0),
        job("b", JobState::Active, 10.0),
    ];
    assert_eq!(watch.observe(&one), QueueState::Busy);
    // The last one fails: the queue is still over.
    let end = [
        job("a", JobState::Done, 100.0),
        job("b", JobState::Error, 10.0),
    ];
    assert_eq!(watch.observe(&end), QueueState::Finished);
    assert_eq!(watch.observe(&end), QueueState::Idle);
}

#[test]
fn pausing_removing_or_failing_alone_is_not_finishing() {
    for last in [
        vec![job("a", JobState::Paused, 50.0)],
        vec![job("a", JobState::Error, 50.0)],
        vec![],
    ] {
        let mut watch = QueueWatch::default();
        watch.observe(&[job("a", JobState::Active, 50.0)]);
        assert_eq!(watch.observe(&last), QueueState::Idle);
    }
    // Rechecking a torrent that was already complete downloads nothing.
    let mut watch = QueueWatch::default();
    watch.observe(&[job("a", JobState::Checking, 100.0)]);
    assert_eq!(
        watch.observe(&[job("a", JobState::Done, 100.0)]),
        QueueState::Idle
    );
}

#[test]
fn only_running_downloads_keep_the_computer_awake() {
    assert!(downloading(&[job("a", JobState::Active, 1.0)]));
    for state in [JobState::Paused, JobState::Queued, JobState::Done] {
        assert!(!downloading(&[job("a", state, 100.0)]));
    }
}

#[test]
fn taskbar_shows_running_then_failed_then_paused() {
    let running = job("a", JobState::Active, 50.0);
    let mut other = job("b", JobState::Active, 0.0);
    other.size_bytes = 3000;
    let failed = job("c", JobState::Error, 20.0);
    let paused = job("d", JobState::Paused, 30.0);
    let done = job("e", JobState::Done, 100.0);
    assert_eq!(
        progress(&[running.clone(), other.clone(), failed.clone(), done.clone()]),
        Progress::Running(0.125)
    );
    assert_eq!(progress(&[failed, paused.clone()]), Progress::Failed(0.2));
    assert_eq!(progress(&[paused, done.clone()]), Progress::Paused(0.3));
    assert_eq!(progress(&[done]), Progress::Hidden);
    let mut unknown = running;
    unknown.size_bytes = 0;
    assert_eq!(progress(&[unknown]), Progress::Busy);
}

#[test]
fn after_actions_round_trip_and_nothing_runs_nothing() {
    for key in ["none", "quit", "sleep", "hibernate", "shutdown"] {
        assert_eq!(AfterAction::from_key(key).key(), key);
    }
    assert_eq!(AfterAction::from_key("x"), AfterAction::Nothing);
    assert!(AfterAction::Nothing.command().is_none());
    assert!(AfterAction::Quit.command().is_none());
}
