//! Saved filters and named column layouts.

#[path = "common/temp.rs"]
mod temp;

use pixeltorrent::commands::{save_ui_prefs, view_jobs, visible_columns};
use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::presets::{
    active_filter, apply_columns, current_columns, delete_columns, delete_filter, match_counts,
    save_columns, save_filter, PresetError, SavedFilter,
};
use pixeltorrent::store::{Store, UiPrefs};
use pixeltorrent::tags::Tags;

const NOW: u64 = 1_000_000_000;
const MIB: u64 = 1 << 20;

fn job(id: &str, name: &str, state: JobState) -> Job {
    Job {
        id: id.to_owned(),
        name: name.to_owned(),
        size_bytes: 700 * MIB,
        progress: 50.0,
        down_speed: 10,
        up_speed: 2,
        peers: 1,
        eta_secs: Some(60),
        state,
        error: None,
        uploaded_total: 0,
        downloaded_bytes: 500,
        fetched_bytes: 0,
        ratio: 0.0,
        added_at: NOW - 3 * 86_400,
        stalled: None,
        priority: Default::default(),
    }
}

fn named(name: &str) -> SavedFilter {
    SavedFilter {
        name: name.into(),
        ..SavedFilter::default()
    }
}

#[test]
fn every_condition_of_a_filter_has_to_hold() {
    let mut tags = Tags::default();
    tags.assign("a", "Anime").unwrap();
    let a = job("a", "Show - 03.mkv", JobState::Active);
    let filter = SavedFilter {
        status: "downloading".into(),
        tags: vec!["Anime".into(), "Movies".into()],
        text: "show".into(),
        min_mb: 500,
        max_mb: 800,
        added_days: 7,
        ..named("new anime")
    };
    assert!(filter.matches(&a, &tags, NOW));

    let fails = |change: &dyn Fn(&mut Job)| {
        let mut other = a.clone();
        change(&mut other);
        !filter.matches(&other, &tags, NOW)
    };
    assert!(fails(&|j| j.state = JobState::Paused));
    assert!(fails(&|j| j.id = "untagged".into()));
    assert!(fails(&|j| j.name = "Other".into()));
    assert!(fails(&|j| j.size_bytes = 499 * MIB));
    assert!(fails(&|j| j.size_bytes = 801 * MIB));
    assert!(fails(&|j| j.added_at = NOW - 8 * 86_400));
    assert!(fails(&|j| j.added_at = 0));
}

#[test]
fn an_unknown_size_never_passes_a_size_condition() {
    let mut unknown = job("a", "magnet", JobState::Active);
    unknown.size_bytes = 0;
    let small = SavedFilter {
        max_mb: 100,
        ..named("small")
    };
    assert!(!small.matches(&unknown, &Tags::default(), NOW));
}

#[test]
fn saving_switches_the_filter_on_and_replaces_the_edited_one() {
    let mut prefs = UiPrefs {
        status_filter: "paused".into(),
        ..UiPrefs::default()
    };
    let big = SavedFilter {
        min_mb: 1024,
        ..named(" Big ")
    };
    save_filter(&mut prefs, big.clone(), "").unwrap();
    assert_eq!(prefs.active_filter, "Big");
    // The status row would narrow the filter further, so it goes back to All.
    assert_eq!(prefs.status_filter, "all");

    let renamed = SavedFilter {
        name: "Huge".into(),
        ..big
    };
    save_filter(&mut prefs, renamed, "Big").unwrap();
    assert_eq!(prefs.saved_filters.len(), 1);
    assert_eq!(active_filter(&prefs).unwrap().name, "Huge");

    delete_filter(&mut prefs, "Huge");
    assert!(prefs.saved_filters.is_empty());
    assert!(prefs.active_filter.is_empty());
}

#[test]
fn a_filter_needs_a_name_a_condition_and_a_sensible_range() {
    let mut prefs = UiPrefs::default();
    let mut save = |filter| save_filter(&mut prefs, filter, "");
    let text = |name: &str| SavedFilter {
        text: "x".into(),
        ..named(name)
    };
    assert_eq!(save(text("  ")), Err(PresetError::NoName));
    assert_eq!(save(text(&"n".repeat(33))), Err(PresetError::NameTooLong));
    assert_eq!(save(named("empty")), Err(PresetError::NoCondition));
    let range = SavedFilter {
        min_mb: 5,
        max_mb: 4,
        ..named("range")
    };
    assert_eq!(save(range), Err(PresetError::SizeRange));
    assert!(prefs.saved_filters.is_empty());
}

#[test]
fn the_active_filter_narrows_the_table() {
    let jobs = [
        job("a", "Alpha", JobState::Active),
        job("b", "Beta", JobState::Paused),
    ];
    let mut prefs = UiPrefs::default();
    let paused = SavedFilter {
        status: "paused".into(),
        ..named("paused")
    };
    save_filter(&mut prefs, paused, "").unwrap();
    let shown = |prefs: &UiPrefs, text: &str| -> Vec<String> {
        view_jobs(&jobs, text, &Tags::default(), "", prefs, NOW)
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    assert_eq!(shown(&prefs, ""), ["b"]);
    // The text box narrows the filter's result further.
    assert!(shown(&prefs, "alpha").is_empty());
    prefs.active_filter.clear();
    assert_eq!(shown(&prefs, ""), ["a", "b"]);
}

#[test]
fn a_column_layout_brings_back_visibility_order_and_widths() {
    let mut prefs = UiPrefs {
        show_size: true,
        show_up: false,
        col_order: vec!["size".into(), "name".into()],
        ..UiPrefs::default()
    };
    prefs.col_widths.insert("size".into(), 90);
    let wanted = visible_columns(&prefs);
    save_columns(&mut prefs, "Sizes").unwrap();
    assert_eq!(current_columns(&prefs), "Sizes");

    let mut other = UiPrefs {
        column_presets: prefs.column_presets.clone(),
        ..UiPrefs::default()
    };
    assert_eq!(current_columns(&other), "");
    assert!(apply_columns(&mut other, "Sizes"));
    assert_eq!(visible_columns(&other), wanted);
    assert!(!apply_columns(&mut other, "missing"));

    // Saving under the same name replaces the layout.
    save_columns(&mut other, "sizes").unwrap();
    assert_eq!(other.column_presets.len(), 1);
    delete_columns(&mut other, "sizes");
    assert!(other.column_presets.is_empty());
}

#[test]
fn filters_and_layouts_survive_a_restart_and_old_settings_load() {
    let dir = std::env::temp_dir().join(format!("pixeltorrent-presets-{}", std::process::id()));
    temp::prepare(&dir);
    let store = Store::open(&dir).unwrap();
    let mut prefs = UiPrefs::default();
    let filter = SavedFilter {
        tags: vec!["Anime".into()],
        ..named("anime")
    };
    save_filter(&mut prefs, filter, "").unwrap();
    save_columns(&mut prefs, "mine").unwrap();
    save_ui_prefs(&store, prefs.clone()).unwrap();
    assert_eq!(store.load_settings().unwrap().ui, prefs);

    let old: UiPrefs = serde_json::from_str("{}").unwrap();
    assert!(old.saved_filters.is_empty() && old.column_presets.is_empty());
}

#[test]
fn match_counts_agrees_with_matching_one_by_one() {
    let jobs = [
        job("a", "Some.Show.S01E01.1080p.WEB.x264-GRP", JobState::Active),
        job("b", "Other Film 2020", JobState::Done),
    ];
    let mut tags = Tags::default();
    tags.assign("a", "Anime").unwrap();
    let filters = [
        SavedFilter {
            text: "some show".to_owned(),
            ..named("text")
        },
        SavedFilter {
            tags: vec!["anime".to_owned()],
            ..named("tag")
        },
        SavedFilter {
            status: "downloading".to_owned(),
            text: "show".to_owned(),
            ..named("both")
        },
    ];
    let one_by_one: Vec<usize> = filters
        .iter()
        .map(|f| jobs.iter().filter(|j| f.matches(j, &tags, NOW)).count())
        .collect();
    assert_eq!(match_counts(&filters, &jobs, &tags, NOW), one_by_one);
    assert_eq!(one_by_one, [1, 1, 1]);
}
