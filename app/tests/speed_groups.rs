//! Speed groups follow the torrents that were really removed.

mod common;

use common::{engine_with, fresh_dir, Fake};
use pixeltorrent::automation::{
    apply_group_choices, Automation, GroupQueue, ThrottleGroup, GROUP_RETRY,
};
use pixeltorrent::commands::remove_jobs_with_history;
use pixeltorrent::engine::{Backend, Engine};
use pixeltorrent::store::Store;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

fn grouped(ids: &[&str]) -> Automation {
    let mut auto = Automation::default();
    auto.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 500,
        up_kbps: 100,
    });
    for id in ids {
        assert!(auto.assign_group(id, "Night"));
    }
    auto
}

/// One UI tick: queue what was removed, then apply it.
fn tick<B: Backend>(auto: Automation, engine: &mut Engine<B>) -> Automation {
    let mut pending: HashMap<String, String> = engine
        .take_removed()
        .into_iter()
        .map(|id| (id, String::new()))
        .collect();
    let job_ids: HashSet<String> = engine.jobs().into_iter().map(|j| j.id).collect();
    let sync = apply_group_choices(&auto, &mut pending, &job_ids, |_| Ok(())).unwrap();
    assert!(pending.is_empty());
    sync.updated.unwrap_or(auto)
}

fn members(auto: &Automation) -> Vec<&str> {
    auto.group_of.keys().map(String::as_str).collect()
}

#[test]
fn groups_survive_a_torrent_list_that_cannot_be_read() {
    let dir = fresh_dir("groups-unreadable");
    let mut engine = engine_with(&dir, Fake::default(), 5);
    std::fs::remove_dir_all(dir.join("resumes")).unwrap();
    std::fs::write(dir.join("resumes"), b"not a folder").unwrap();
    assert!(engine.load_resumes().is_err());

    let auto = tick(grouped(&["aa", "bb"]), &mut engine);

    assert_eq!(members(&auto), ["aa", "bb"]);
}

#[test]
fn every_removal_clears_the_group_of_that_torrent_only() {
    let dir = fresh_dir("groups-removed");
    let store = Store::open(&dir).unwrap();
    let mut engine = engine_with(&dir, Fake::default(), 5);
    let ids = ["aa", "bb", "cc", "dd"];
    for id in ids {
        engine.add(id.into(), id.into(), String::new()).unwrap();
    }
    let auto = tick(grouped(&ids), &mut engine);
    assert_eq!(members(&auto), ids);

    remove_jobs_with_history(&mut engine, &store, &["aa".to_owned()], false).unwrap();
    let auto = tick(auto, &mut engine);
    assert_eq!(members(&auto), ["bb", "cc", "dd"]);

    let two = ["bb".to_owned(), "cc".to_owned()];
    remove_jobs_with_history(&mut engine, &store, &two, true).unwrap();
    let auto = tick(auto, &mut engine);
    assert_eq!(members(&auto), ["dd"]);
}

#[test]
fn a_seeding_goal_removal_clears_the_group() {
    let dir = fresh_dir("groups-goal");
    let mut fake = Fake::default();
    fake.stats.size_bytes = 100;
    fake.stats.downloaded_bytes = 100;
    let mut engine = engine_with(&dir, fake, 5);
    engine.set_seeding(0.0, 1, true);
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    for _ in 0..4 {
        engine.tick_elapsed(1);
    }
    assert!(engine.jobs().is_empty());

    let auto = tick(grouped(&["aa", "other"]), &mut engine);

    assert_eq!(members(&auto), ["other"]);
}

#[test]
fn a_torrent_added_again_at_once_is_not_reported_as_removed() {
    let dir = fresh_dir("groups-readd");
    let mut engine = engine_with(&dir, Fake::default(), 5);
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    engine.remove("aa", false).unwrap();
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    assert!(engine.take_removed().is_empty());
}

#[test]
fn a_failed_group_save_is_reported_once_and_retried_later() {
    let mut queue = GroupQueue::default();
    let start = Instant::now();
    assert!(queue.due(start).is_none(), "nothing queued, nothing to do");

    queue.push("aa", "Night");
    assert!(queue.due(start).is_some());
    assert!(queue.failed(start), "the first failure is reported");
    assert!(queue.due(start + Duration::from_secs(1)).is_none());

    let later = start + GROUP_RETRY;
    let applied = queue.due(later).expect("the choice is still queued");
    assert!(!queue.failed(later), "the same problem is not repeated");

    queue.push("aa", "Day");
    queue.push("bb", "");
    queue.saved(&applied);
    let left = queue.due(later).expect("changed while saving");
    assert_eq!(left.get("aa").map(String::as_str), Some("Day"));
    assert_eq!(left.len(), 2);
    queue.saved(&left);
    assert!(queue.due(later).is_none());
    queue.push("cc", "Night");
    assert!(queue.failed(later), "a new problem is reported again");
}

#[test]
fn a_newer_saved_choice_replaces_the_one_waiting_for_a_retry() {
    let mut queue = GroupQueue::default();
    let start = Instant::now();
    queue.push("aa", "Night");
    queue.push("bb", "Night");
    queue.failed(start);

    queue.superseded("aa");

    let choices = queue.due(start).expect("saving works again");
    assert_eq!(choices.keys().collect::<Vec<_>>(), ["bb"]);
}

#[test]
fn a_choice_waiting_for_a_retry_is_due_on_exit() {
    let mut queue = GroupQueue::default();
    let start = Instant::now();
    queue.push("aa", "Night");
    queue.failed(start);
    assert!(queue.due(start).is_none());
    queue.retry_now();
    assert!(queue.due(start).is_some());
}

#[test]
fn a_choice_made_while_saving_fails_is_tried_and_reported_at_once() {
    let mut queue = GroupQueue::default();
    let start = Instant::now();
    queue.push("aa", "Night");
    assert!(queue.failed(start));

    queue.push("bb", "Day");
    let choices = queue.due(start).expect("a new choice does not wait");
    assert_eq!(choices.len(), 2);
    assert!(queue.failed(start), "the second choice is reported too");
    assert!(queue.due(start).is_none());
}
