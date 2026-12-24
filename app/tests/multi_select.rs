//! Multi-selection rules and the bulk actions that run on the selection.

#[path = "common/mod.rs"]
mod common;
use pixeltorrent::commands::{
    bulk_summary, create_jobs_tag, pause_jobs, recheck_summary, removal_choice, resume_jobs,
    selection_all, selection_plain, selection_range, selection_retain, selection_toggle,
    set_jobs_tag, CmdError, RecheckOutcome, Selection,
};
use pixeltorrent::engine::JobState;
use pixeltorrent::store::Store;
use pixeltorrent::tags::Tags;

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn plain_ctrl_shift_and_all_build_the_expected_selection() {
    let shown = ids(&["a", "b", "c", "d", "e"]);
    assert_eq!(selection_plain("c"), ids(&["c"]));
    assert_eq!(
        selection_toggle(&ids(&["a", "b"]), "c"),
        ids(&["a", "b", "c"])
    );
    assert_eq!(
        selection_toggle(&ids(&["a", "b", "c"]), "b"),
        ids(&["a", "c"])
    );
    assert_eq!(selection_toggle(&[], "x"), ids(&["x"]));
    assert_eq!(selection_range(&shown, "b", "d"), ids(&["b", "c", "d"]));
    assert_eq!(selection_range(&shown, "d", "b"), ids(&["b", "c", "d"]));
    assert_eq!(selection_range(&shown, "a", "a"), ids(&["a"]));
    // A missing anchor or target falls back to the clicked row only.
    assert_eq!(selection_range(&shown, "gone", "c"), ids(&["c"]));
    assert_eq!(selection_range(&shown, "a", "gone"), ids(&["gone"]));
    assert_eq!(selection_all(&shown), shown);
}

#[test]
fn sorting_keeps_the_same_ids_and_filtering_drops_hidden_ones() {
    let sorted = ids(&["d", "b", "a", "c"]);
    let selected = ids(&["a", "c", "d"]);
    // Order in the shown list does not change which torrents are selected.
    assert_eq!(selection_retain(&selected, &sorted), selected);
    // Filtering out hidden rows drops them instead of picking a neighbour.
    assert_eq!(selection_retain(&selected, &ids(&["d", "b"])), ids(&["d"]));
    assert!(selection_retain(&selected, &ids(&["x"])).is_empty());
}

#[test]
fn a_right_click_reselects_unless_the_row_is_really_selected() {
    let shown = ids(&["a", "b", "c", "d"]);
    let mut sel = Selection::default();
    sel.click(&shown, "a", false, false);
    sel.click(&shown, "b", true, false);
    sel.menu("b");
    assert_eq!(sel.ids, ids(&["a", "b"]));
    assert_eq!(sel.detail, None);
    // An old paint can still show "c" as selected; what counts is the selection.
    sel.menu("c");
    assert_eq!(sel.ids, ids(&["c"]));
    assert_eq!(sel.detail.as_deref(), Some("c"));
}

#[test]
fn a_range_follows_the_rows_on_screen_from_the_first_click() {
    let mut sel = Selection::default();
    sel.click(&ids(&["a", "b", "c", "d"]), "b", false, false);
    // The rows were sorted anew; the range is what lies between them now.
    sel.click(&ids(&["d", "b", "a", "c"]), "a", false, true);
    assert_eq!(sel.ids, ids(&["b", "a"]));
    assert_eq!(sel.anchor.as_deref(), Some("b"));
    sel.all(&ids(&["c", "a"]));
    assert_eq!(sel.ids, ids(&["c", "a"]));
    assert_eq!(sel.anchor.as_deref(), Some("c"));
    // A row that left the screen leaves the selection.
    sel.prune(&ids(&["a", "b"]));
    assert_eq!(sel.ids, ids(&["a"]));
    assert_eq!(sel.detail.as_deref(), Some("a"));
}

#[test]
fn a_removal_names_every_torrent_it_will_hit() {
    let dir = common::fresh_dir("multi-remove");
    let mut engine = common::engine_with(&dir, common::Fake::default(), 5);
    for (id, name) in [("aa", "Alpha"), ("bb", "Beta"), ("cc", "Gamma")] {
        engine.add(id.into(), name.into(), String::new()).unwrap();
    }
    let (asked, names) = removal_choice(&engine, &ids(&["cc", "gone", "aa"]));
    let asked: Vec<String> = asked.into_iter().map(|(id, _)| id).collect();
    assert_eq!(asked, ids(&["cc", "aa"]));
    assert_eq!(names, ids(&["Gamma", "Alpha"]));
}

#[test]
fn rechecking_one_torrent_shows_its_own_result() {
    let outcome = RecheckOutcome {
        summary: "3 of 4 pieces good, 1 missing.".into(),
        verified_pieces: 3,
        missing_pieces: 1,
        damaged_pieces: 0,
        repaired: false,
        complete: false,
    };
    let error = CmdError {
        code: "verify_fail".into(),
        message: "no metadata".into(),
    };
    let one = std::slice::from_ref(&outcome);
    assert_eq!(recheck_summary(one, &[]), outcome.summary);
    assert_eq!(
        recheck_summary(&[], std::slice::from_ref(&error)),
        "Force recheck failed: no metadata"
    );
    assert_eq!(
        recheck_summary(one, &[error]),
        "Rechecked 1 of 2; 1 failed: no metadata"
    );
}

#[test]
fn tags_that_cannot_be_saved_count_for_no_torrent() {
    let dir = common::fresh_dir("multi-tags-unsaved");
    let store = Store::open(&dir).unwrap();
    let selected = ids(&["aa", "bb", "cc", "dd"]);
    assert_eq!(set_jobs_tag(&store, &selected, "Old", true).changed, 4);
    // Saving goes through a file of this name; a folder is in its way.
    std::fs::create_dir(dir.join("tags.tmp")).unwrap();
    let outcome = set_jobs_tag(&store, &selected, "Anime", true);
    let summary = bulk_summary("Tagged", outcome.changed, &outcome.errors);
    assert!(
        summary.starts_with("Tagged 0 of 4; 4 failed: "),
        "{summary}"
    );
}

#[test]
fn bulk_pause_and_resume_keep_going_after_one_failure() {
    let dir = common::fresh_dir("multi-pause");
    let mut engine = common::engine_with(&dir, common::Fake::default(), 5);
    engine
        .add("aa".into(), "Alpha".into(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "Beta".into(), String::new())
        .unwrap();
    engine
        .add("cc".into(), "Gamma".into(), String::new())
        .unwrap();
    let order = ids(&["missing", "aa", "bb"]);
    let outcome = pause_jobs(&mut engine, &order);
    assert_eq!(outcome.changed, 2);
    assert_eq!(outcome.errors.len(), 1);
    assert_eq!(outcome.errors[0].code, "not_found");
    let jobs = engine.jobs();
    for id in ["aa", "bb"] {
        assert_eq!(
            jobs.iter().find(|j| j.id == id).unwrap().state,
            JobState::Paused
        );
    }
    assert_eq!(
        jobs.iter().find(|j| j.id == "cc").unwrap().state,
        JobState::Active
    );

    let resume = resume_jobs(&mut engine, &ids(&["missing", "aa", "bb"]));
    assert_eq!(resume.changed, 2);
    assert_eq!(resume.errors.len(), 1);
    assert!(engine
        .jobs()
        .iter()
        .filter(|j| j.id == "aa" || j.id == "bb")
        .all(|j| j.state == JobState::Active));
}

#[test]
fn bulk_tags_assign_and_remove_every_selected_torrent() {
    let dir = common::fresh_dir("multi-tags");
    let store = Store::open(&dir).unwrap();
    let selected = ids(&["aa", "bb"]);
    let outcome = set_jobs_tag(&store, &selected, "Anime", true);
    assert_eq!(outcome.changed, 2);
    assert!(outcome.errors.is_empty());
    let tags = store.load_tags().unwrap();
    assert!(tags.is_assigned("aa", "anime"));
    assert!(tags.is_assigned("bb", "Anime"));
    // The other torrent is untouched.
    assert!(!tags.is_assigned("cc", "Anime"));

    let outcome = set_jobs_tag(&store, &selected, "anime", false);
    assert_eq!(outcome.changed, 2);
    let tags = store.load_tags().unwrap();
    assert!(!tags.is_assigned("aa", "Anime"));
    assert!(!tags.is_assigned("bb", "Anime"));
    assert!(tags.names.iter().any(|n| n == "Anime"));

    let (name, count) = create_jobs_tag(&store, &selected, "  Keep  ").unwrap();
    assert_eq!(name, "Keep");
    assert_eq!(count, 2);
    let tags = store.load_tags().unwrap();
    assert!(tags.is_assigned("aa", "Keep") && tags.is_assigned("bb", "Keep"));

    let bad = set_jobs_tag(&store, &selected, "   ", true);
    assert_eq!(bad.changed, 0);
    assert_eq!(bad.errors[0].code, "bad_tag");
}

#[test]
fn unassign_is_case_insensitive_and_keeps_other_tags() {
    let mut tags = Tags::default();
    tags.assign("aa", "Show").unwrap();
    tags.assign("aa", "Keep").unwrap();
    assert!(tags.unassign("aa", "show"));
    assert!(!tags.unassign("aa", "show"));
    assert!(tags.is_assigned("aa", "Keep"));
    assert!(!tags.is_assigned("aa", "Show"));
    assert!(!tags.unassign("missing", "Keep"));
}

#[test]
fn bulk_summary_names_successes_and_first_failure() {
    assert_eq!(bulk_summary("Paused", 1, &[]), "Paused 1 torrent");
    assert_eq!(bulk_summary("Paused", 3, &[]), "Paused 3 torrents");
    let errors = vec![CmdError {
        code: "not_found".into(),
        message: "unknown torrent: x".into(),
    }];
    assert_eq!(
        bulk_summary("Paused", 2, &errors),
        "Paused 2 of 3; 1 failed: unknown torrent: x"
    );
    assert_eq!(
        bulk_summary("Paused", 0, &errors),
        "Paused 0 of 1; 1 failed: unknown torrent: x"
    );
}
