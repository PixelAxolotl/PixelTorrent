//! Backup/restore of settings, feeds, rules and followed shows, plus the
//! recommended blocklist preset and its cached refresh.

#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::backup::{self, BackupError};
use pixeltorrent::blocklist::{self, CacheUse};
use pixeltorrent::rules::DownloadRule;
use pixeltorrent::series::Series;
use pixeltorrent::store::{Feed, Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-bk-test-{}-{n}", std::process::id()));
    temp::prepare(&dir);
    dir
}

fn populated(dir: &PathBuf) -> Store {
    let store = Store::open(dir).unwrap();
    let mut settings = Settings {
        max_active: 9,
        save_path: dir.join("dl").to_string_lossy().into_owned(),
        ..Settings::default()
    };
    settings.quiet.minimize_to_tray = true;
    store.save_settings(&settings).unwrap();
    store
        .add_feed(&Feed::new("https://example.com/rss.xml", "frieren"))
        .unwrap();
    store.save_rules(&[DownloadRule::new("My rule")]).unwrap();
    store.save_series(&[Series::new("s1", "Frieren")]).unwrap();
    let mut picks = pixeltorrent::following::Picks::new();
    picks.insert("frieren".into(), "SubsPlease".into());
    store.save_picks(&picks).unwrap();
    store
}

#[test]
fn backup_round_trips_into_an_empty_store() {
    let src_dir = fresh_dir();
    let src = populated(&src_dir);
    let json = backup::to_json(&backup::create(&src, 1234).unwrap()).unwrap();

    let dst_dir = fresh_dir();
    let dst = Store::open(&dst_dir).unwrap();
    let parsed = backup::parse(&json).unwrap();
    assert_eq!(parsed.created_at, 1234);
    let summary = backup::restore(&dst, &parsed).unwrap();
    assert_eq!((summary.feeds, summary.rules, summary.series), (1, 1, 1));
    assert!(summary.to_string().contains("Restart"));

    let settings = dst.load_settings().unwrap();
    assert_eq!(settings.max_active, 9);
    assert!(settings.quiet.minimize_to_tray);
    assert_eq!(dst.load_feeds().unwrap().len(), 1);
    assert_eq!(dst.load_rules().unwrap()[0].name, "My rule");
    assert_eq!(dst.load_series().unwrap()[0].title, "Frieren");
    assert_eq!(
        dst.load_picks().unwrap().get("frieren").unwrap(),
        "SubsPlease"
    );
}

#[test]
fn restore_replaces_what_was_there() {
    let src = populated(&fresh_dir());
    let b = backup::create(&src, 1).unwrap();
    let dst = populated(&fresh_dir());
    dst.add_feed(&Feed::new("https://other.example/feed", "x"))
        .unwrap();
    assert_eq!(dst.load_feeds().unwrap().len(), 2);
    backup::restore(&dst, &b).unwrap();
    assert_eq!(dst.load_feeds().unwrap().len(), 1);
}

#[test]
fn unrelated_or_newer_files_are_rejected_without_touching_anything() {
    assert!(matches!(
        backup::parse(r#"{"hello":"world"}"#),
        Err(BackupError::NotABackup)
    ));
    assert!(matches!(
        backup::parse("not json"),
        Err(BackupError::Json(_))
    ));
    assert!(matches!(
        backup::parse(r#"{"app":"PixelTorrent","format":99}"#),
        Err(BackupError::TooNew(99))
    ));
    // Right header but a damaged body is an error, not a partial restore.
    assert!(backup::parse(r#"{"app":"PixelTorrent","format":1,"settings":5}"#).is_err());
}

#[test]
fn recommended_preset_turns_everything_on() {
    let mut s = Settings {
        blocklist_path: "C:\\old.txt".into(),
        ..Settings::default()
    };
    blocklist::apply_recommended(&mut s);
    assert!(s.blocklist_enabled && s.quiet.blocklist_auto_update);
    assert_eq!(s.blocklist_url, blocklist::RECOMMENDED_URL);
    assert!(s.blocklist_path.is_empty());
    assert!(s.blocklist_url.starts_with("https://"));
    assert_eq!(s.quiet.blocklist_update_days, 7);
}

fn files_in(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect()
}

fn lay_out(files: &std::collections::BTreeMap<String, Vec<u8>>) -> PathBuf {
    let dir = fresh_dir();
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    dir
}

const MARKER: &str = "restore-journal.json";

/// The store before a restore, after it, and the marker written in between.
fn interrupted_restore() -> [std::collections::BTreeMap<String, Vec<u8>>; 3] {
    let backup = backup::create(&populated(&fresh_dir()), 1).unwrap();
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store
        .add_feed(&Feed::new("https://old.example/feed", "old"))
        .unwrap();
    store.save_series(&[Series::new("o", "Old")]).unwrap();
    store.save_rules(&[DownloadRule::new("Old rule")]).unwrap();
    store.save_rules(&[DownloadRule::new("Old two")]).unwrap();
    let old = files_in(&dir);
    let mut marker = Default::default();
    let _ = store.restore_episode_history_with(None, &[], |_| {
        marker = files_in(&dir);
        Err::<(), _>("stop")
    });
    assert_eq!(files_in(&dir), old, "a failed restore leaves no marker");
    marker.retain(|name, _| name.starts_with(MARKER));
    backup::restore(&store, &backup).unwrap();
    let new = files_in(&dir);
    assert!(!new.keys().any(|name| name.starts_with(MARKER)));
    [old, new, marker]
}

#[test]
fn a_restore_cut_off_at_any_step_is_undone_at_the_next_start() {
    let [old, new, marker] = interrupted_restore();
    assert_eq!(marker.len(), 2);
    let changed: Vec<_> = new.iter().filter(|(n, b)| old.get(*n) != Some(b)).collect();
    assert!(changed.len() > 8);
    for step in 0..=changed.len() {
        let mut files = old.clone();
        files.extend(marker.clone());
        files.extend(
            changed[..step]
                .iter()
                .map(|(n, b)| ((*n).clone(), (*b).clone())),
        );
        let dir = lay_out(&files);
        let store = Store::open(&dir).unwrap();
        assert!(store.restore_notice().is_some());
        assert_eq!(files_in(&dir), old, "cut off after {step} files");
        assert!(Store::open(&dir).unwrap().restore_notice().is_none());
    }
    // Cut off while the marker was written or removed: nothing to undo.
    let mut files = new.clone();
    files.insert(format!("{MARKER}.bak"), marker[MARKER].clone());
    let dir = lay_out(&files);
    assert!(Store::open(&dir).unwrap().restore_notice().is_none());
    assert_eq!(files_in(&dir), new);
}

#[test]
fn a_damaged_restore_marker_uses_its_spare_copy_or_says_so() {
    let [old, new, marker] = interrupted_restore();
    let mut files = new.clone();
    files.extend(marker);
    files.insert(MARKER.to_owned(), b"{\"files\":[{".to_vec());
    let dir = lay_out(&files);
    assert!(Store::open(&dir).unwrap().restore_notice().is_some());
    assert_eq!(files_in(&dir), old);

    files.insert(format!("{MARKER}.bak"), Vec::new());
    let dir = lay_out(&files);
    let store = Store::open(&dir).unwrap();
    let notice = store.restore_notice().unwrap();
    assert!(notice.contains("could not be undone"), "{notice}");
    let mut left = files_in(&dir);
    left.retain(|name, _| !name.contains(".unreadable-"));
    assert_eq!(left, new, "nothing is guessed");
    assert!(Store::open(&dir).unwrap().restore_notice().is_none());
}

/// A store, and a backup whose restore fails after the settings were written.
fn before_a_failed_restore() -> (PathBuf, Store, backup::Backup) {
    let mut backup = backup::create(&populated(&fresh_dir()), 1).unwrap();
    backup.settings.max_active = 3;
    let dir = fresh_dir();
    let store = populated(&dir);
    // Written twice, so there is a `.bak` to put back.
    store
        .save_settings(&store.load_settings().unwrap())
        .unwrap();
    std::fs::create_dir(dir.join("rules.tmp")).unwrap();
    (dir, store, backup)
}

/// The app keeps running after a restore that failed, and saves things.
#[test]
fn what_is_saved_after_a_failed_restore_is_not_undone_at_the_next_start() {
    for settings_saved in [false, true] {
        let (dir, store, backup) = before_a_failed_restore();
        let settings = std::fs::read(dir.join("settings.json")).unwrap();
        let blocker = dir.join("settings.tmp");
        let outcome = store.restore_episode_history_with(None, &backup.series, |_| {
            store.save_settings(&backup.settings)?;
            std::fs::create_dir(&blocker)?;
            store.save_rules(&backup.rules)
        });
        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("settings main file"), "{err}");
        std::fs::remove_dir(&blocker).unwrap();
        std::fs::remove_dir(dir.join("rules.tmp")).unwrap();

        store
            .add_feed(&Feed::new("https://new.example/feed", "new"))
            .unwrap();
        if settings_saved {
            let mut newer = store.load_settings().unwrap();
            newer.max_active = 5;
            store.save_settings(&newer).unwrap();
        }
        drop(store);

        let store = Store::open(&dir).unwrap();
        assert_eq!(store.load_feeds().unwrap().len(), 2, "saved since");
        let notice = store.restore_notice().unwrap();
        if settings_saved {
            assert_eq!(store.load_settings().unwrap().max_active, 5);
            assert!(notice.contains("saved again"), "{notice}");
        } else {
            assert!(std::fs::read(dir.join("settings.json")).unwrap() == settings);
            assert!(notice.contains("put back"), "{notice}");
        }
        assert!(!files_in(&dir).keys().any(|n| n.starts_with("restore-")));
        assert!(Store::open(&dir).unwrap().restore_notice().is_none());
        backup::restore(&store, &backup).unwrap();
        assert_eq!(store.load_settings().unwrap().max_active, 3);
    }
}

#[test]
fn an_unreadable_list_of_a_failed_restore_is_told() {
    let dir = fresh_dir();
    drop(populated(&dir));
    let list = dir.join("restore-left.json");
    std::fs::write(&list, "[{").unwrap();
    let store = Store::open(&dir).unwrap();
    let notice = store.restore_notice().unwrap();
    assert!(notice.contains("is damaged"), "{notice}");
    assert!(Store::open(&dir).unwrap().restore_notice().is_none());

    // One that only cannot be read now is tried again.
    std::fs::create_dir(&list).unwrap();
    let store = Store::open(&dir).unwrap();
    let notice = store.restore_notice().unwrap();
    assert!(notice.contains("the next start tries again"), "{notice}");
    assert_eq!(store.load_settings().unwrap().max_active, 9);
}

/// The disk is still full at the next start.
#[test]
fn the_app_opens_when_what_a_failed_restore_left_cannot_be_saved_again() {
    let (dir, store, backup) = before_a_failed_restore();
    let settings = std::fs::read(dir.join("settings.json")).unwrap();
    let blocker = dir.join("settings.tmp");
    let outcome = store.restore_episode_history_with(None, &backup.series, |_| {
        store.save_settings(&backup.settings)?;
        std::fs::create_dir(&blocker)?;
        store.save_rules(&backup.rules)
    });
    outcome.unwrap_err();
    let list = std::fs::read(dir.join("restore-left.json")).unwrap();
    std::fs::create_dir(dir.join("restore-left.tmp")).unwrap();

    let store = Store::open(&dir).unwrap();
    let notice = store.restore_notice().unwrap();
    assert!(
        notice.contains("settings.json could not be put back"),
        "{notice}"
    );
    assert!(std::fs::read(dir.join("restore-left.json")).unwrap() == list);

    std::fs::remove_dir(&blocker).unwrap();
    std::fs::remove_dir(dir.join("restore-left.tmp")).unwrap();
    let store = Store::open(&dir).unwrap();
    assert!(store
        .restore_notice()
        .unwrap()
        .contains("put back as before"));
    assert!(std::fs::read(dir.join("settings.json")).unwrap() == settings);
}

/// It cannot be told later whether such a file was saved again.
#[test]
fn a_file_that_cannot_be_read_after_a_failed_restore_keeps_its_old_copy() {
    let (dir, store, backup) = before_a_failed_restore();
    let path = dir.join("settings.json");
    let mut copies: Vec<Vec<u8>> = Vec::new();
    for round in 1..=7_usize {
        let max_active = 10 + round as u32;
        let settings = std::fs::read(&path).unwrap();
        let outcome = store.restore_episode_history_with(None, &backup.series, |_| {
            store.save_settings(&backup.settings)?;
            // Reading a folder fails, as reading a file held by another program.
            std::fs::remove_file(&path)?;
            std::fs::create_dir(&path)?;
            store.save_rules(&backup.rules)
        });
        let err = outcome.unwrap_err().to_string();
        assert!(err.contains("settings.json cannot be read"), "{err}");
        std::fs::remove_dir(&path).unwrap();
        // Five at most. The older ones stay as they are.
        let slot = round.min(5);
        let name = |slot: usize| match slot {
            1 => "restore-journal.kept".to_owned(),
            n => format!("restore-journal-{n}.kept"),
        };
        assert!(err.contains(&name(slot)), "{err}");
        assert_eq!(err.contains("replaces an earlier copy"), round > 5, "{err}");
        let mut kept = files_in(&dir);
        kept.retain(|name, _| name.starts_with("restore-journal"));
        assert_eq!(kept.len(), slot);
        let newest = kept[&name(slot)].clone();
        copies.truncate(slot - 1);
        for (at, copy) in copies.iter().enumerate() {
            assert!(kept[&name(at + 1)] == *copy, "copy {} changed", at + 1);
        }
        copies.push(newest.clone());
        let kept: serde_json::Value = serde_json::from_slice(&newest).unwrap();
        let files = kept["files"].as_array().unwrap();
        let old = files.iter().find(|f| f["name"] == "settings.json").unwrap();
        assert!(old["main"] == serde_json::json!(settings));

        let mut newer = backup.settings.clone();
        newer.max_active = max_active;
        store.save_settings(&newer).unwrap();
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.load_settings().unwrap().max_active, max_active);
        assert!(dir.join("restore-journal.kept").exists(), "never applied");
    }
}

/// Another program has the marker open.
#[cfg(windows)]
#[test]
fn a_marker_that_cannot_be_removed_undoes_nothing_saved_later() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, store, backup) = before_a_failed_restore();
    let mut held = None;
    let outcome = store.restore_episode_history_with(None, &backup.series, |_| {
        let mut options = std::fs::File::options();
        // Shared for reading and writing, not for deleting.
        held = Some(options.read(true).share_mode(3).open(dir.join(MARKER))?);
        store.save_settings(&backup.settings)?;
        store.save_rules(&backup.rules)
    });
    let err = outcome.unwrap_err().to_string();
    assert!(err.contains(MARKER), "the user is told: {err}");
    assert_eq!(store.load_settings().unwrap().max_active, 9);
    store
        .add_feed(&Feed::new("https://new.example/feed", "new"))
        .unwrap();
    std::fs::remove_dir(dir.join("rules.tmp")).unwrap();
    assert!(
        backup::restore(&store, &backup).is_err(),
        "no second marker"
    );
    drop(store);

    let store = Store::open(&dir).unwrap();
    assert_eq!(store.load_feeds().unwrap().len(), 2, "saved since");
    assert!(store.restore_notice().unwrap().contains(MARKER));
    drop(held);
    let store = Store::open(&dir).unwrap();
    assert_eq!(store.load_feeds().unwrap().len(), 2);
    assert!(store.restore_notice().is_none());
    assert!(!files_in(&dir).keys().any(|n| n.starts_with("restore-")));
    backup::restore(&store, &backup).unwrap();
}

fn fetcher(ok: bool) -> impl Fn(&str) -> Result<Vec<u8>, String> {
    move |_url| {
        if ok {
            Ok(b"Bad Org:1.2.3.4-1.2.3.10\n".to_vec())
        } else {
            Err("network down".to_owned())
        }
    }
}

#[test]
fn cached_blocklist_is_reused_until_stale_and_survives_a_failed_refresh() {
    let dir = fresh_dir();
    let out = dir.join("blocklist.normalized.txt");
    let day = Duration::from_secs(86_400);
    let now = SystemTime::now();

    // First run: nothing saved, so it downloads.
    let (_, how) =
        blocklist::prepare_with_cache("https://x/list", &out, &fetcher(true), day, now).unwrap();
    assert_eq!(how, CacheUse::Fresh);
    assert!(out.exists());
    // The file was written just now, so "now" must come after it.
    let now = SystemTime::now();

    // Young copy: no download even though the fetcher would fail.
    let (_, how) =
        blocklist::prepare_with_cache("https://x/list", &out, &fetcher(false), day, now).unwrap();
    assert_eq!(how, CacheUse::Cached);

    // Old copy and the network is down: keep using the saved list.
    let later = now + Duration::from_secs(3 * 86_400);
    let (_, how) =
        blocklist::prepare_with_cache("https://x/list", &out, &fetcher(false), day, later).unwrap();
    assert!(matches!(how, CacheUse::Stale(e) if e.contains("network down")));

    // Old copy and the network is back: refreshed.
    let (_, how) =
        blocklist::prepare_with_cache("https://x/list", &out, &fetcher(true), day, later).unwrap();
    assert_eq!(how, CacheUse::Fresh);
}

#[test]
fn first_download_failure_with_no_saved_copy_is_an_error() {
    let dir = fresh_dir();
    let out = dir.join("blocklist.normalized.txt");
    assert!(blocklist::prepare_with_cache(
        "https://x/list",
        &out,
        &fetcher(false),
        Duration::from_secs(60),
        SystemTime::now()
    )
    .is_err());
}

#[test]
fn one_click_blocklist_command_saves_valid_settings() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let base = Settings {
        save_path: dir.join("dl").to_string_lossy().into_owned(),
        ..Settings::default()
    };
    store.save_settings(&base).unwrap();
    let saved = pixeltorrent::commands::use_recommended_blocklist(&store).unwrap();
    assert!(saved.blocklist_enabled && saved.quiet.blocklist_auto_update);
    assert_eq!(
        store.load_settings().unwrap().blocklist_url,
        blocklist::RECOMMENDED_URL
    );
}

#[test]
fn deny_all_fallback_is_never_reused_as_the_downloaded_list() {
    let dir = fresh_dir();
    let out = dir.join("blocklist.normalized.txt");
    let day = Duration::from_secs(86_400);

    // First run with the network down: fail closed, but leave the cache empty.
    let denied = blocklist::write_deny_all(&out).unwrap();
    assert_ne!(denied, out);
    assert!(!out.exists());
    assert!(blocklist::load_file(&denied)
        .unwrap()
        .contains("8.8.8.8".parse().unwrap()));

    // A cache that an older build filled with deny-all is downloaded again,
    // however young it is.
    blocklist::write_normalized(&out, &blocklist::deny_all()).unwrap();
    let (path, how) = blocklist::prepare_with_cache(
        "https://x/list",
        &out,
        &fetcher(true),
        day,
        SystemTime::now(),
    )
    .unwrap();
    assert_eq!(how, CacheUse::Fresh);
    assert!(!blocklist::load_file(&path)
        .unwrap()
        .contains("8.8.8.8".parse().unwrap()));

    // And it is no fallback when the download fails.
    blocklist::write_normalized(&out, &blocklist::deny_all()).unwrap();
    assert!(blocklist::prepare_with_cache(
        "https://x/list",
        &out,
        &fetcher(false),
        day,
        SystemTime::now()
    )
    .is_err());
}
