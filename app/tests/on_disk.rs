//! Episodes already on disk (PT-10): scanning chosen folders, asking about
//! unclear files and not downloading confirmed episodes again.
use pixeltorrent::missing::{compute_missing, episode_coverage, EpisodeCoverage, MissingResult};
use pixeltorrent::on_disk::{self, Match, Row};
use pixeltorrent::series::{evaluate_candidate, record_episode, JobAction, Series};
use pixeltorrent::store::{series_id_for, Store};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-on-disk-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(root: &Path, rel: &str) -> String {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"video").unwrap();
    path.to_string_lossy().into_owned()
}

fn show(title: &str) -> Series {
    let mut series = Series::new(&series_id_for(title), title);
    series.exact = true;
    series
}

/// The keys and certainty of every match for the one file in `rel`.
fn scan_one(rel: &str, shows: &[Series]) -> Vec<(String, Vec<String>, bool)> {
    let dir = temp("one");
    put(&dir, rel);
    let report = on_disk::scan(&[dir.to_string_lossy().into_owned()], shows);
    report
        .matches
        .into_iter()
        .map(|m| (m.series_title, m.keys, m.sure))
        .collect()
}

fn one(title: &str, key: &str, sure: bool) -> (String, Vec<String>, bool) {
    (title.to_owned(), vec![key.to_owned()], sure)
}

/// A show with downloads recorded in these seasons.
fn with_seasons(title: &str, keys: &[&str]) -> Series {
    let mut series = show(title);
    for key in keys {
        series
            .episodes
            .insert((*key).to_owned(), Default::default());
    }
    series
}

#[test]
fn a_file_naming_the_show_and_episode_is_a_sure_match() {
    let shows = [show("Sousou no Frieren"), show("Dandadan")];
    assert_eq!(
        scan_one("[Group] Sousou no Frieren - 03 [1080p].mkv", &shows),
        vec![one("Sousou no Frieren", "E03", true)]
    );
    assert_eq!(
        scan_one("Dandadan/Season 02/Dandadan - S02E05.mkv", &shows),
        vec![one("Dandadan", "S02E05", true)]
    );
    assert_eq!(
        scan_one("Sousou.no.Frieren.S01E04.1080p.WEB.x265-GRP.mp4", &shows),
        vec![one("Sousou no Frieren", "S01E04", true)]
    );
}

#[test]
fn punctuation_a_file_name_cannot_hold_is_ignored() {
    let shows = [show("Re:Zero - Starting Life")];
    assert_eq!(
        scan_one("Re Zero - Starting Life - S01E02.mkv", &shows),
        vec![one("Re:Zero - Starting Life", "S01E02", true)]
    );
}

#[test]
fn an_alias_is_a_sure_match() {
    let mut frieren = show("Sousou no Frieren");
    frieren.aliases = vec!["Frieren Beyond Journeys End".to_owned()];
    assert_eq!(
        scan_one("Frieren Beyond Journey's End - 07.mkv", &[frieren]),
        vec![one("Sousou no Frieren", "E07", true)]
    );
}

#[test]
fn a_longer_title_is_asked_about() {
    let shows = [show("Dandadan")];
    assert_eq!(
        scan_one("Dandadan Gaiden - 02.mkv", &shows),
        vec![one("Dandadan", "E02", false)]
    );
}

#[test]
fn a_file_without_a_show_name_is_asked_about_using_its_folders() {
    let shows = [show("Dandadan")];
    assert_eq!(
        scan_one("Dandadan/Season 2/04.mkv", &shows),
        vec![one("Dandadan", "S02E04", false)]
    );
    assert_eq!(
        scan_one("Dandadan/S01E03.mkv", &shows),
        vec![one("Dandadan", "S01E03", false)]
    );
}

#[test]
fn an_unnumbered_file_of_a_show_with_several_seasons_is_asked_about() {
    let shows = [with_seasons("Dandadan", &["S01E01", "S02E01"])];
    assert_eq!(
        scan_one("Dandadan - 05.mkv", &shows),
        vec![
            one("Dandadan", "S01E05", false),
            one("Dandadan", "S02E05", false),
        ]
    );
}

#[test]
fn files_that_are_no_episode_of_a_followed_show_are_only_counted() {
    let dir = temp("none");
    put(&dir, "Another Show - 01.mkv");
    put(&dir, "Dandadan - 01.srt");
    put(&dir, "Dandadan - 12.5 [1080p].mkv");
    put(&dir, "Dandadan - sample.mkv");
    put(&dir, "Dandadan Movie.mkv");
    let report = on_disk::scan(&[dir.to_string_lossy().into_owned()], &[show("Dandadan")]);
    assert!(report.matches.is_empty(), "{:?}", report.matches);
    assert_eq!(report.unmatched, 4);
}

#[test]
fn a_folder_that_cannot_be_read_is_reported() {
    let missing = temp("gone").join("nope").to_string_lossy().into_owned();
    let report = on_disk::scan(std::slice::from_ref(&missing), &[]);
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].contains(&missing));
}

fn skip_reason(series: &Series, title: &str) -> (JobAction, String) {
    let decision = evaluate_candidate(series, title, 0);
    (decision.action, decision.reason)
}

fn ignored() -> (JobAction, String) {
    (JobAction::Ignore, "on-disk".to_owned())
}

#[test]
fn an_episode_on_disk_is_not_downloaded() {
    let mut series = show("Dandadan");
    series.on_disk.insert("E03".to_owned());
    series.on_disk.insert("S02E05".to_owned());
    for title in [
        "[Group] Dandadan - 03 [1080p]",
        "Dandadan S01E03 1080p",
        "Dandadan S02E05 2160p",
    ] {
        assert_eq!(skip_reason(&series, title), ignored(), "{title}");
    }
    assert_eq!(
        skip_reason(&series, "Dandadan S02E03 1080p").0,
        JobAction::Add
    );
    assert_eq!(
        skip_reason(&series, "[Group] Dandadan - 05 [1080p]").0,
        JobAction::Add
    );
}

#[test]
fn an_absolute_number_stays_known_after_a_season_hint() {
    let mut series = show("Dandadan");
    series.last_episode = Some((Some(2), 14));
    series.on_disk.insert("E15".to_owned());
    assert_eq!(skip_reason(&series, "[G] Dandadan - 15 [1080p]"), ignored());
}

#[test]
fn a_batch_takes_only_the_episodes_not_on_disk() {
    let mut series = show("Dandadan");
    series.on_disk.insert("S01E01".to_owned());
    let decision = evaluate_candidate(&series, "Dandadan S01E01-E02 1080p", 0);
    assert_eq!(decision.action, JobAction::Add);
    assert_eq!(decision.keys, vec!["S01E02"]);
}

#[test]
fn a_season_pack_is_skipped_when_episodes_of_the_season_are_on_disk() {
    let mut series = show("Dandadan");
    series.on_disk.insert("S02E01".to_owned());
    assert_eq!(
        skip_reason(&series, "Dandadan S02 1080p BATCH").1,
        "season-covered"
    );
}

/// What the app downloaded itself keeps its upgrade rules, also when the
/// scanned folders include the download folder.
#[test]
fn a_recorded_download_can_still_be_upgraded() {
    let mut series = show("Dandadan");
    series.profile.wait_hours = 24;
    let first = evaluate_candidate(&series, "Dandadan S01E01 720p", 0);
    record_episode(&mut series, &first, "job", "Dandadan S01E01 720p", "l", 0);
    series.on_disk.insert("S01E01".to_owned());
    assert_eq!(
        skip_reason(&series, "Dandadan S01E01 1080p").0,
        JobAction::Upgrade
    );
}

#[test]
fn episodes_on_disk_are_not_missing() {
    let mut series = show("Dandadan");
    series.on_disk.extend(["E02".to_owned(), "E03".to_owned()]);
    for key in ["S01E01", "S01E04"] {
        let decision = evaluate_candidate(&series, &format!("Dandadan {key}"), 0);
        record_episode(&mut series, &decision, "job", "t", "l", 0);
    }
    assert_eq!(
        episode_coverage(&series, &[], &[], "S01E02"),
        EpisodeCoverage::Downloaded
    );
    let result = compute_missing(&series, &[], &[], &[]);
    assert!(
        matches!(&result, MissingResult::Episodes(list, _) if list.is_empty()),
        "{result:?}"
    );
}

fn store_with(shows: &[Series]) -> Store {
    let store = Store::open(temp("store")).unwrap();
    for s in shows {
        store.upsert_series(s).unwrap();
    }
    store
}

fn on_disk_of(store: &Store) -> Vec<String> {
    store.load_series().unwrap()[0]
        .on_disk
        .iter()
        .cloned()
        .collect()
}

fn ticks(rows: &[Row]) -> Vec<bool> {
    rows.iter().map(|r| r.ticked).collect()
}

fn matches(rows: &[Row]) -> Vec<(Match, bool)> {
    rows.iter().map(|r| (r.found.clone(), r.ticked)).collect()
}

#[test]
fn only_confirmed_matches_count_and_the_choice_is_remembered() {
    let store = store_with(&[show("Dandadan")]);
    let dir = temp("confirm");
    let sure = put(&dir, "Dandadan - 01.mkv");
    put(&dir, "Dandadan Gaiden - 02.mkv");
    on_disk::add_folder(&store, &dir.to_string_lossy()).unwrap();

    let (rows, _) = on_disk::review(&store).unwrap();
    // Sure matches start ticked, unclear ones do not.
    assert_eq!(ticks(&rows), vec![true, false]);
    assert!(
        on_disk_of(&store).is_empty(),
        "nothing counts before saving"
    );

    on_disk::confirm(&store, &matches(&rows)).unwrap();
    assert_eq!(on_disk_of(&store), vec!["E01"]);

    // Unticking is remembered, and takes the episode back.
    let unticked: Vec<_> = rows.iter().map(|r| (r.found.clone(), false)).collect();
    on_disk::confirm(&store, &unticked).unwrap();
    assert!(on_disk_of(&store).is_empty());
    let (rows, _) = on_disk::review(&store).unwrap();
    assert_eq!(ticks(&rows), vec![false, false]);
    assert!(Path::new(&sure).is_file());
}

/// A file deleted outside the app never starts a new download by itself.
#[test]
fn a_confirmed_file_that_is_gone_stays_listed_and_counted() {
    let store = store_with(&[show("Dandadan")]);
    let dir = temp("deleted");
    let file = put(&dir, "Dandadan - 01.mkv");
    on_disk::add_folder(&store, &dir.to_string_lossy()).unwrap();
    let (rows, _) = on_disk::review(&store).unwrap();
    on_disk::confirm(&store, &matches(&rows)).unwrap();
    std::fs::remove_file(&file).unwrap();

    let (rows, _) = on_disk::review(&store).unwrap();
    assert_eq!(ticks(&rows), vec![true]);
    assert!(rows[0].gone);
    assert_eq!(on_disk_of(&store), vec!["E01"]);
}

#[test]
fn removing_a_folder_forgets_its_files() {
    let store = store_with(&[show("Dandadan")]);
    let dir = temp("remove");
    put(&dir, "Dandadan - 01.mkv");
    let dir = dir.to_string_lossy().into_owned();
    on_disk::add_folder(&store, &dir).unwrap();
    let (rows, _) = on_disk::review(&store).unwrap();
    on_disk::confirm(&store, &matches(&rows)).unwrap();

    on_disk::remove_folder(&store, &dir).unwrap();
    assert!(on_disk::folders(&store).unwrap().is_empty());
    assert!(on_disk_of(&store).is_empty());
}

#[test]
fn a_folder_must_exist_and_is_listed_once() {
    let store = store_with(&[]);
    let dir = temp("add").to_string_lossy().into_owned();
    assert!(on_disk::add_folder(&store, "relative/path").is_err());
    on_disk::add_folder(&store, &dir).unwrap();
    on_disk::add_folder(&store, &dir).unwrap();
    assert_eq!(on_disk::folders(&store).unwrap(), vec![dir]);
}

#[test]
fn a_file_is_ticked_as_one_thing_only() {
    let shows = [with_seasons("Dandadan", &["S01E01", "S02E01"])];
    let dir = temp("tick");
    put(&dir, "Dandadan - 05.mkv");
    let saved = on_disk::OnDisk::default();
    let report = on_disk::scan(&[dir.to_string_lossy().into_owned()], &shows);
    let mut rows = on_disk::rows(&saved, &shows, &report);
    on_disk::tick(&mut rows, 0, true);
    on_disk::tick(&mut rows, 1, true);
    assert_eq!(ticks(&rows), vec![false, true]);
    on_disk::tick(&mut rows, 1, false);
    assert_eq!(ticks(&rows), vec![false, false]);
}

/// The folder list stays on this computer, so a restored backup must not bring
/// episodes that no list here holds.
#[test]
fn a_restored_backup_takes_its_episodes_from_this_computer() {
    let from = store_with(&[show("Dandadan")]);
    let dir = temp("backup");
    put(&dir, "Dandadan - 01.mkv");
    on_disk::add_folder(&from, &dir.to_string_lossy()).unwrap();
    let (rows, _) = on_disk::review(&from).unwrap();
    on_disk::confirm(&from, &matches(&rows)).unwrap();
    let backup = pixeltorrent::backup::create(&from, 0).unwrap();

    let to = store_with(&[]);
    pixeltorrent::backup::restore(&to, &backup).unwrap();
    assert!(on_disk_of(&to).is_empty());
    pixeltorrent::backup::restore(&from, &backup).unwrap();
    assert_eq!(on_disk_of(&from), vec!["E01"]);
}
