#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    all_jobs_paused, autofit_column_widths, bulk_status_counts, dropped_torrent, format_speed,
    move_column, query_jobs, remove_title, reset_columns, resolve_column_widths, save_ui_prefs,
    set_column_visible, status_counts, tray_tooltip, visible_column_count, visible_columns,
    visible_job_ids, SortField, StatusFilter,
};
use pixeltorrent::engine::{Job, JobState};
use pixeltorrent::store::{ContentLayout, Store, UiPrefs};
use pixeltorrent::tags::Tags;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-ui-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

fn job(id: &str, name: &str, state: JobState) -> Job {
    Job {
        id: id.to_owned(),
        name: name.to_owned(),
        size_bytes: 1_000,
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
        added_at: 0,
        stalled: None,
        priority: Default::default(),
    }
}

#[test]
fn ui_prefs_default_to_compact_with_reference_columns() {
    let prefs = UiPrefs::default();
    assert!(prefs.compact_view);
    assert_eq!(prefs.status_filter, "all");
    assert_eq!(prefs.sort_by, "queue");
    assert!(prefs.show_status);
    assert!(prefs.show_progress);
    assert!(prefs.show_down);
    assert!(prefs.show_up);
    assert!(prefs.show_eta);
    assert!(prefs.show_ratio);
    assert!(prefs.show_added);
    assert!(!prefs.show_size);
    assert!(!prefs.show_peers);
}

#[test]
fn ui_prefs_round_trip_through_settings() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let prefs = UiPrefs {
        compact_view: false,
        status_filter: "active".into(),
        sort_by: "down".into(),
        sort_desc: true,
        show_peers: true,
        show_size: true,
        ..Default::default()
    };
    save_ui_prefs(&store, prefs.clone()).unwrap();
    assert_eq!(store.load_settings().unwrap().ui, prefs);
    // Unrelated settings keys remain intact when only prefs are saved.
    let mut settings = store.load_settings().unwrap();
    settings.poll_secs = 3600;
    settings.save_path = dir.join("downloads").to_string_lossy().into_owned();
    pixeltorrent::commands::save_settings(&store, &settings).unwrap();
    assert_eq!(store.load_settings().unwrap().ui, prefs);
}

#[test]
fn old_settings_without_ui_prefs_use_compact_defaults() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"x","poll_secs":300}"#,
    )
    .unwrap();
    assert_eq!(store.load_settings().unwrap().ui, UiPrefs::default());
}

#[test]
fn status_counts_cover_every_state() {
    let jobs = vec![
        job("a", "Alpha", JobState::Active),
        job("b", "Beta", JobState::Queued),
        job("c", "Gamma", JobState::Paused),
        job("d", "Delta", JobState::Done),
        job("e", "Epsilon", JobState::Error),
        job("f", "Zeta", JobState::Active),
    ];
    let c = status_counts(&jobs);
    assert_eq!(
        (
            c.all,
            c.downloading,
            c.paused,
            c.seeding,
            c.finished,
            c.attention
        ),
        (6, 3, 1, 1, 0, 1)
    );
}

#[test]
fn queue_sort_keeps_manual_order_and_reverses_on_desc() {
    let jobs = vec![
        job("a", "Zeta", JobState::Active),
        job("b", "Alpha", JobState::Active),
        job("c", "Middle", JobState::Active),
    ];
    let asc: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Queue, false)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(asc, ["a", "b", "c"]);
    let desc: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Queue, true)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(desc, ["c", "b", "a"]);
}

#[test]
fn name_sort_is_case_insensitive_and_eta_none_sinks() {
    let jobs = vec![
        job("a", "beta", JobState::Active),
        job("b", "Alpha", JobState::Active),
        job("c", "gamma", JobState::Active),
    ];
    let names: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Name, false)
        .into_iter()
        .map(|j| j.name)
        .collect();
    assert_eq!(names, ["Alpha", "beta", "gamma"]);

    let mut no_eta = job("d", "NoEta", JobState::Paused);
    no_eta.eta_secs = None;
    let mut quick = job("e", "Quick", JobState::Active);
    quick.eta_secs = Some(5);
    let mut slow = job("f", "Slow", JobState::Active);
    slow.eta_secs = Some(500);
    let mut list = vec![no_eta, quick, slow];
    let ids = |desc: bool| -> Vec<String> {
        query_jobs(&list, "", StatusFilter::All, SortField::Eta, desc)
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    assert_eq!(ids(false), ["e", "f", "d"]);
    assert_eq!(ids(true), ["f", "e", "d"]);
    list.clear();
}

#[test]
fn text_filter_combines_with_status_and_numeric_sorts() {
    let mut a = job("a", "Ubuntu ISO", JobState::Active);
    a.down_speed = 100;
    a.ratio = 0.2;
    let mut b = job("b", "Ubuntu Archive", JobState::Paused);
    b.down_speed = 500;
    let mut c = job("c", "Debian ISO", JobState::Active);
    c.down_speed = 300;
    let jobs = vec![a, b, c];

    let active: Vec<String> = query_jobs(
        &jobs,
        "ubuntu",
        StatusFilter::Downloading,
        SortField::DownSpeed,
        true,
    )
    .into_iter()
    .map(|j| j.id)
    .collect();
    // A paused, unfinished job has a group of its own.
    assert_eq!(active, ["a"]);
    assert_eq!(StatusFilter::of(&jobs[1]), StatusFilter::Paused);
    assert_eq!(StatusFilter::from_key("paused").as_key(), "paused");

    let all_ubuntu: Vec<String> = query_jobs(
        &jobs,
        "ubuntu",
        StatusFilter::All,
        SortField::DownSpeed,
        true,
    )
    .into_iter()
    .map(|j| j.id)
    .collect();
    assert_eq!(all_ubuntu, ["b", "a"]);

    let ratios: Vec<String> = query_jobs(&jobs, "", StatusFilter::All, SortField::Ratio, true)
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(ratios.first().map(String::as_str), Some("a"));
    assert_eq!(ratios.last().map(String::as_str), Some("b"));
}

#[test]
fn every_app_window_sets_the_theme_icon() {
    let ui = include_str!("../ui/main.slint");
    let mut windows = 0;
    for (at, _) in ui.match_indices("inherits Window {") {
        let before = &ui[..at];
        let name = before
            .rsplit("component ")
            .next()
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or("?");
        let block = &ui[at..(at + 1200).min(ui.len())];
        assert!(
            block.contains(
                "icon: root.dark-theme ? @image-url(\"../assets/icon.png\") : @image-url(\"../assets/icon-light.png\");"
            ),
            "{name} has no window icon"
        );
        windows += 1;
    }
    assert_eq!(windows, 3, "expected Main, AddWindow and FilesWindow");
}

#[test]
fn every_job_lands_in_one_sidebar_group() {
    let mut complete = job("a", "Alpha", JobState::Paused);
    complete.progress = 100.0;
    let mut partial = job("b", "Beta", JobState::Paused);
    partial.progress = 40.0;
    assert_eq!(StatusFilter::of(&complete), StatusFilter::Finished);
    assert_eq!(StatusFilter::of(&partial), StatusFilter::Paused);
    assert_eq!(
        StatusFilter::of(&job("c", "Gamma", JobState::Done)),
        StatusFilter::Seeding
    );
    // All there, waiting for the VPN or a free slot: not "Downloading".
    let mut waiting = job("w", "Waiting", JobState::Queued);
    waiting.progress = 100.0;
    assert_eq!(StatusFilter::of(&waiting), StatusFilter::Finished);
    let mut seeding = job("s", "Seeding", JobState::Active);
    seeding.progress = 100.0;
    assert_eq!(StatusFilter::of(&seeding), StatusFilter::Seeding);
    assert_eq!(
        StatusFilter::of(&job("d", "Delta", JobState::Error)),
        StatusFilter::Attention
    );
    for key in [
        "all",
        "downloading",
        "paused",
        "seeding",
        "finished",
        "attention",
    ] {
        assert_eq!(StatusFilter::from_key(key).as_key(), key);
    }
}

#[test]
fn only_existing_torrent_files_are_accepted_when_dropped() {
    let dir = fresh_dir();
    let torrent = dir.join("Show.TORRENT");
    let other = dir.join("notes.txt");
    std::fs::write(&torrent, b"d").unwrap();
    std::fs::write(&other, b"x").unwrap();
    assert_eq!(
        dropped_torrent(&torrent),
        Some(torrent.to_string_lossy().into_owned())
    );
    assert_eq!(dropped_torrent(&other), None);
    assert_eq!(dropped_torrent(&dir.join("missing.torrent")), None);
}

#[test]
fn settings_without_column_widths_load_cleanly() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"x","poll_secs":300,"ui":{"compact_view":false,"show_size":true}}"#,
    )
    .unwrap();
    let settings = store.load_settings().unwrap();
    let prefs = settings.ui;
    assert!(!prefs.compact_view);
    assert!(prefs.show_size);
    assert!(prefs.col_widths.is_empty());
    assert!(prefs.col_order.is_empty());
    assert_eq!(resolve_column_widths(&prefs)["status"], 64);
}

#[test]
fn tray_tooltip_tracks_empty_paused_and_live_speeds() {
    assert_eq!(tray_tooltip(&[]), "PixelTorrent");
    assert!(!all_jobs_paused(&[]));

    let paused = vec![job("p", "Paused", JobState::Paused)];
    assert!(all_jobs_paused(&paused));
    assert_eq!(tray_tooltip(&paused), "PixelTorrent — Paused");

    let finished = vec![
        job("d", "Done", JobState::Done),
        job("e", "Error", JobState::Error),
    ];
    assert!(!all_jobs_paused(&finished));
    // A finished torrent seeds; one with an error transfers nothing.
    assert_eq!(tray_tooltip(&finished), "PixelTorrent — ↓ 10 B/s · ↑ 2 B/s");

    let mut a = job("a", "Active", JobState::Active);
    a.down_speed = 1_048_576;
    a.up_speed = 2048;
    let mut b = job("b", "Also active", JobState::Active);
    b.down_speed = 512;
    b.up_speed = 1024;
    let mut p = job("p", "Paused", JobState::Paused);
    p.down_speed = 9_999_999;
    let jobs = vec![a, b, p];
    assert!(!all_jobs_paused(&jobs));
    assert_eq!(tray_tooltip(&jobs), "PixelTorrent — ↓ 1.0 MB/s · ↑ 3 kB/s");
    assert_eq!(format_speed(1023), "1023 B/s");
    assert_eq!(format_speed(1536), "2 kB/s");
}

#[test]
fn paused_rule_ignores_lists_without_paused_jobs() {
    assert!(!all_jobs_paused(&[
        job("a", "Active", JobState::Active),
        job("p", "Paused", JobState::Paused),
    ]));
    assert!(!all_jobs_paused(&[job("q", "Queued", JobState::Queued)]));
    assert!(!all_jobs_paused(&[job(
        "c",
        "Checking",
        JobState::Checking
    )]));
    assert!(all_jobs_paused(&[
        job("p", "Paused", JobState::Paused),
        job("d", "Done", JobState::Done),
    ]));
}

#[test]
fn remove_title_names_one_torrent_and_counts_many() {
    assert_eq!(
        remove_title(&["Ubuntu ISO".to_owned()]),
        "Remove \"Ubuntu ISO\"?"
    );
    assert_eq!(remove_title(&["".to_owned()]), "Remove 1 torrent?");
    assert_eq!(remove_title(&["  ".to_owned()]), "Remove 1 torrent?");
    assert_eq!(
        remove_title(&["A".to_owned(), "B".to_owned(), "C".to_owned()]),
        "Remove 3 torrents?"
    );
    assert_eq!(remove_title(&[]), "Remove 0 torrents?");
}

#[test]
fn bulk_status_counts_cover_checking_and_ignore_missing_ids() {
    let jobs = vec![
        job("a", "Active", JobState::Active),
        job("b", "Paused", JobState::Paused),
        job("c", "Checking", JobState::Checking),
        job("d", "Error", JobState::Error),
        job("e", "Queued", JobState::Queued),
        job("f", "Done", JobState::Done),
    ];
    let ids: Vec<String> = ["a", "b", "c", "d", "e", "f", "missing"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let counts = bulk_status_counts(&jobs, &ids);
    assert_eq!(
        (counts.total, counts.startable, counts.stoppable),
        (6, 2, 3)
    );
}

#[test]
fn visible_job_ids_intersect_clicked_status_text_and_tag() {
    let jobs = vec![
        job("a", "Ubuntu ISO", JobState::Paused),
        job("b", "Debian ISO", JobState::Checking),
        job("c", "Fedora ISO", JobState::Done),
        job("d", "Arch ISO", JobState::Error),
        job("e", "Mint ISO", JobState::Active),
    ];
    let mut tags = Tags::default();
    for id in ["a", "b", "c"] {
        tags.assign(id, "linux").unwrap();
    }
    tags.assign("d", "other").unwrap();

    let ids = |text: &str, status: StatusFilter, tag: &str| {
        visible_job_ids(&jobs, text, status, &tags, tag)
    };
    assert_eq!(ids("ubuntu", StatusFilter::Paused, ""), ["a"]);
    assert_eq!(ids("iso", StatusFilter::Downloading, "linux"), ["b"]);
    assert_eq!(ids("", StatusFilter::Seeding, "linux"), ["c"]);
    assert!(ids("", StatusFilter::Attention, "linux").is_empty());
    assert!(ids("mint", StatusFilter::Seeding, "").is_empty());
    assert_eq!(ids("", StatusFilter::Attention, "other"), ["d"]);
    assert_eq!(ids("", StatusFilter::Downloading, ""), ["b", "e"]);
}

#[test]
fn last_visible_column_cannot_be_hidden() {
    let mut prefs = UiPrefs {
        show_status: true,
        show_progress: false,
        show_size: false,
        show_down: false,
        show_up: false,
        show_peers: false,
        show_eta: false,
        show_ratio: false,
        show_added: false,
        ..Default::default()
    };
    assert_eq!(visible_column_count(&prefs), 1);
    assert!(!set_column_visible(&mut prefs, "status", false));
    assert!(prefs.show_status);
    assert!(!set_column_visible(&mut prefs, "bogus", true));
    assert!(set_column_visible(&mut prefs, "eta", true));
    assert_eq!(visible_column_count(&prefs), 2);
    assert!(set_column_visible(&mut prefs, "status", false));
    assert!(!prefs.show_status);
    assert_eq!(visible_column_count(&prefs), 1);
    assert!(!set_column_visible(&mut prefs, "eta", false));
    assert!(prefs.show_eta);
}

#[test]
fn column_widths_resolve_clamp_autofit_and_reset() {
    let mut prefs = UiPrefs {
        col_widths: BTreeMap::from([
            ("status".to_owned(), 999),
            ("progress".to_owned(), 10),
            ("unknown".to_owned(), 50),
        ]),
        ..Default::default()
    };
    let widths = resolve_column_widths(&prefs);
    assert_eq!(widths["status"], 110);
    assert_eq!(widths["progress"], 88);
    assert_eq!(widths["size"], 56);
    assert_eq!(widths["down"], 62);
    assert_eq!(widths.len(), 9);

    let mut huge = job("big", "Big", JobState::Active);
    huge.down_speed = u64::MAX;
    huge.up_speed = u64::MAX;
    huge.peers = 123_456_789;
    huge.eta_secs = Some(u64::MAX);
    huge.progress = 100.0;
    let fitted = autofit_column_widths(&[huge]);
    assert_eq!(fitted["progress"], 88);
    assert_eq!(fitted["peers"], 76);
    assert_eq!(fitted["down"], 104);
    assert_eq!(fitted["up"], 104);
    assert_eq!(fitted["eta"], 84);
    assert_eq!(fitted["status"], 56);
    let empty = autofit_column_widths(&[]);
    assert_eq!(empty["progress"], 88);

    prefs.compact_view = false;
    prefs.status_filter = "active".into();
    prefs.sort_by = "down".into();
    prefs.sort_desc = true;
    prefs.dark_theme = true;
    prefs.show_size = true;
    prefs.show_status = false;
    prefs.set_layout(ContentLayout::NoSubfolder);
    reset_columns(&mut prefs);
    let defaults = UiPrefs::default();
    assert_eq!(prefs.show_status, defaults.show_status);
    assert_eq!(prefs.show_progress, defaults.show_progress);
    assert_eq!(prefs.show_size, defaults.show_size);
    assert_eq!(prefs.show_down, defaults.show_down);
    assert_eq!(prefs.show_up, defaults.show_up);
    assert_eq!(prefs.show_peers, defaults.show_peers);
    assert_eq!(prefs.show_eta, defaults.show_eta);
    assert_eq!(prefs.show_ratio, defaults.show_ratio);
    assert_eq!(prefs.show_added, defaults.show_added);
    assert!(prefs.col_widths.is_empty());
    assert!(!prefs.compact_view);
    assert_eq!(prefs.status_filter, "active");
    assert_eq!(prefs.sort_by, "down");
    assert!(prefs.sort_desc);
    assert!(prefs.dark_theme);
    assert_eq!(prefs.layout(), ContentLayout::NoSubfolder);
}

#[test]
fn reordered_columns_survive_visibility_changes_and_reload() {
    let mut prefs = UiPrefs {
        col_order: ["down", "unknown", "down", "name"]
            .map(str::to_owned)
            .to_vec(),
        ..Default::default()
    };
    let keys = |prefs: &UiPrefs| {
        visible_columns(prefs)
            .into_iter()
            .map(|(key, _, _)| key)
            .collect::<Vec<_>>()
    };
    assert_eq!(&keys(&prefs)[..4], ["down", "name", "status", "progress"]);
    assert!(move_column(&mut prefs, "status", "down"));
    assert!(set_column_visible(&mut prefs, "down", false));
    assert_eq!(&keys(&prefs)[..3], ["status", "name", "progress"]);

    let store = Store::open(fresh_dir()).unwrap();
    save_ui_prefs(&store, prefs).unwrap();
    let mut prefs = store.load_settings().unwrap().ui;
    assert!(set_column_visible(&mut prefs, "down", true));
    assert_eq!(&keys(&prefs)[..4], ["status", "down", "name", "progress"]);
    assert!(move_column(&mut prefs, "status", "progress"));
    assert_eq!(&keys(&prefs)[..4], ["down", "name", "progress", "status"]);
    reset_columns(&mut prefs);
    assert_eq!(keys(&prefs), keys(&UiPrefs::default()));
}

#[test]
fn feed_count_is_singular_for_one() {
    use pixeltorrent::commands::feed_count;
    assert_eq!(feed_count(0), "0 feeds");
    assert_eq!(feed_count(1), "1 feed");
    assert_eq!(feed_count(2), "2 feeds");
}

#[test]
fn refresh_result_says_updated_or_how_many_failed() {
    use pixeltorrent::commands::refresh_result;
    assert_eq!(refresh_result(3, 0), "Feeds updated");
    assert_eq!(refresh_result(1, 1), "1 of 1 feed failed to update");
    assert_eq!(refresh_result(3, 2), "2 of 3 feeds failed to update");
}

#[test]
fn torrent_list_shows_short_names_and_keeps_unknown_ones() {
    use pixeltorrent::release::display_name;
    for (raw, shown) in [
        (
            "[SubsPlease] Sousou no Frieren - 07 (1080p) [ABCD1234].mkv",
            "Sousou no Frieren  E07",
        ),
        (
            "Show.Name.S02E05.1080p.WEB-DL.AAC2.0.H.264-GRP",
            "Show Name  S02 E05",
        ),
        ("[Group] Show S01E01-E12 [1080p]", "Show  S01 E01-E12"),
        ("[Group] Show S02 Complete (1080p)", "Show  S02 batch"),
        (
            "[Group] Kaiju No 8 S01E01-E12 [1080p]",
            "Kaiju No 8  S01 E01-E12",
        ),
        ("Some.Movie.2023.1080p.BluRay.x264-GRP", "Some Movie 2023"),
        (
            "[Beatrice-Raws] Eiga Koe no Katachi [BDRip 1920x1036 x264 FLAC]",
            "Eiga Koe no Katachi",
        ),
        (
            "[SubsPlease] Akebi-chan no Sailor-fuku (01-12) (1080p) [Batch]",
            "Akebi-chan no Sailor-fuku  E01-E12",
        ),
        (
            "[SubsPlease] Boku no Kokoro no Yabai Yatsu - 12.5 (1080p) [67210C23].mkv",
            "Boku no Kokoro no Yabai Yatsu  E12.5",
        ),
        (
            "[SubsPlease] Boku no Kokoro no Yabai Yatsu Movie (1080p) [9A6FA95C].mkv",
            "Boku no Kokoro no Yabai Yatsu Movie",
        ),
        (
            "[SubsPlease] Horimiya (01-13) (1080p) [Batch]",
            "Horimiya  E01-E13",
        ),
        (
            "[SubsPlease] Tantei wa Mou, Shindeiru. (01-12) (1080p) [Batch]",
            "Tantei wa Mou, Shindeiru  E01-E12",
        ),
    ] {
        assert_eq!(display_name(raw), shown, "{raw}");
    }
    for raw in [
        "ubuntu-24.04-desktop-amd64.iso",
        "archlinux-2026.12.01-x86_64.iso",
        "Big Buck Bunny",
        "Area 51",
        "My Holiday Photos 2023",
        "Album Collection (01-12)",
        "3f786850e387550fdab836ed7e6dc881de23001b",
    ] {
        assert_eq!(display_name(raw), raw);
    }
}

#[test]
fn torrent_list_sorts_and_searches_by_the_short_name() {
    let jobs = vec![
        job("z", "[Zed] Alpha Show - 02 [1080p].mkv", JobState::Active),
        job("a", "[Ace] Beta Show - 01 [1080p].mkv", JobState::Active),
    ];
    let ids = |needle: &str| -> Vec<String> {
        query_jobs(&jobs, needle, StatusFilter::All, SortField::Name, false)
            .into_iter()
            .map(|j| j.id)
            .collect()
    };
    assert_eq!(ids(""), ["z", "a"]);
    assert_eq!(ids("alpha show  e02"), ["z"]);
    assert_eq!(ids("[ace]"), ["a"]);
}

#[test]
fn uploads_of_seeding_torrents_count_in_the_totals() {
    let mut seeding = job("s", "Seeding", JobState::Done);
    (seeding.down_speed, seeding.up_speed) = (0, 5000);
    let mut paused = job("p", "Paused", JobState::Paused);
    paused.up_speed = 9_999_999;
    let jobs = [job("a", "Active", JobState::Active), seeding, paused];
    assert_eq!(pixeltorrent::commands::total_speeds(&jobs), (10, 5002));
    assert_eq!(tray_tooltip(&jobs), "PixelTorrent — ↓ 10 B/s · ↑ 5 kB/s");
}

#[test]
fn the_filter_finds_words_in_any_order_and_the_info_hash() {
    let hash = "0123456789abcdef0123456789abcdef01234567";
    let jobs = [
        job(hash, "Ubuntu.24.04.Desktop", JobState::Active),
        job("ff", "Ubuntu.24.04.Server", JobState::Active),
    ];
    let found = |text: &str| -> usize {
        query_jobs(&jobs, text, StatusFilter::All, SortField::Queue, false).len()
    };
    assert_eq!(found(""), 2);
    assert_eq!(found("ubuntu"), 2);
    assert_eq!(found(" desktop  UBUNTU "), 1);
    assert_eq!(found("desktop server"), 0);
    assert_eq!(found("0123456789AB"), 1);
    assert_eq!(found(hash), 1);
    // Too short to mean a hash.
    assert_eq!(found("01234"), 0);
}

#[test]
fn the_size_of_a_selection_says_what_is_left() {
    use pixeltorrent::commands::selection_size;
    let sized = |size: u64, here: u64| Job {
        size_bytes: size,
        downloaded_bytes: here,
        ..job("a", "A", JobState::Active)
    };
    const GIB: u64 = 1 << 30;
    let text = |jobs: &[Job]| selection_size(jobs.iter());
    assert_eq!(text(&[]), "");
    // A magnet link whose size is not known yet.
    assert_eq!(text(&[sized(0, 0)]), "");
    let whole = text(&[sized(2 * GIB, 2 * GIB)]);
    assert!(!whole.contains("left") && whole.starts_with('2'), "{whole}");
    let part = text(&[sized(2 * GIB, 2 * GIB), sized(2 * GIB, GIB)]);
    assert!(part.starts_with('4') && part.ends_with(" left"), "{part}");
}

#[test]
fn a_selection_the_vpn_holds_does_not_show_as_paused() {
    use pixeltorrent::commands::all_user_paused;
    let paused = job("a", "a", JobState::Paused);
    let mut held = job("b", "b", JobState::Paused);
    held.error = Some(pixeltorrent::engine::VPN_WAITING.to_owned());
    assert!(all_user_paused([Some(&paused)]));
    assert!(!all_user_paused([Some(&held)]));
    assert!(!all_user_paused([Some(&paused), Some(&held)]));
    assert!(!all_user_paused([Some(&paused), None]));
    assert!(!all_user_paused(Vec::<Option<&Job>>::new()));
}

#[test]
fn the_open_file_menu_shows_short_names_where_they_tell_files_apart() {
    use pixeltorrent::release::file_labels;
    let paths = [
        "Show/[SubsPlease] Sousou no Frieren - 07 (1080p) [ABCD1234].mkv",
        "Show/[SubsPlease] Sousou no Frieren - 08 (1080p) [0000AAAA].mkv",
        // A subtitle keeps its name, or it would read like its video.
        "Show/[SubsPlease] Sousou no Frieren - 08 (1080p).en.srt",
        // Two versions of one episode shorten to the same text.
        "Show/[Ace] Beta Show - 01 (720p).mkv",
        "Show/[Ace] Beta Show - 01 (1080p).mkv",
        "readme.txt",
    ];
    assert_eq!(
        file_labels(&paths),
        [
            "Sousou no Frieren  E07",
            "Sousou no Frieren  E08",
            "Show/[SubsPlease] Sousou no Frieren - 08 (1080p).en.srt",
            "Show/[Ace] Beta Show - 01 (720p).mkv",
            "Show/[Ace] Beta Show - 01 (1080p).mkv",
            "readme.txt",
        ]
    );
}
