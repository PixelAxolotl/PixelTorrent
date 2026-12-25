use pixeltorrent::series::{evaluate_candidate, record_episode, JobAction, Series};

const HOUR: u64 = 3600;

fn show(ranked: bool) -> Series {
    let mut s = Series::new("show", "Show");
    s.profile.preferred_groups = vec!["First".into(), "Second".into()];
    s.profile.ranked_groups = ranked;
    s.profile.wait_hours = 24;
    s
}

fn title(group: &str) -> String {
    format!("[{group}] Show - 01 [1080p]")
}

fn offer(s: &mut Series, group: &str, now: u64) -> JobAction {
    let decision = evaluate_candidate(s, &title(group), now);
    let job = if decision.action == JobAction::Hold {
        ""
    } else {
        "job"
    };
    record_episode(s, &decision, job, &title(group), "magnet:?x", now);
    decision.action
}

#[test]
fn without_ranking_any_listed_group_downloads_at_once() {
    assert_eq!(offer(&mut show(false), "Second", 0), JobAction::Add);
}

#[test]
fn a_better_group_takes_over_the_hold_without_restarting_the_wait() {
    let mut s = show(true);
    assert_eq!(offer(&mut s, "Other", 0), JobAction::Hold);
    assert_eq!(offer(&mut s, "Second", HOUR), JobAction::Hold);
    let held = s.episodes.values().next().unwrap();
    assert_eq!(held.group, "Second");
    assert_eq!(held.pending_upgrade_until, Some(24 * HOUR));
    assert_eq!(offer(&mut s, "Other", 2 * HOUR), JobAction::Ignore);
    assert_eq!(offer(&mut s, "First", 3 * HOUR), JobAction::Add);
}

#[test]
fn after_the_wait_a_worse_group_does_not_replace_the_held_one() {
    let mut s = show(true);
    assert_eq!(offer(&mut s, "Second", 0), JobAction::Hold);
    assert_eq!(offer(&mut s, "Other", 25 * HOUR), JobAction::Ignore);
    assert_eq!(offer(&mut s, "Second", 25 * HOUR), JobAction::Add);
}
