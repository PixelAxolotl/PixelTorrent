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
