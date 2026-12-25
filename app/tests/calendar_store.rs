#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::backup;
use pixeltorrent::calendar_model::{AiringEpisode, AnilistShow, WatchedShow};
use pixeltorrent::store::{CalendarCache, CalendarWatch, Store, StoreError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-calendar-store-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

fn show(id: u64) -> WatchedShow {
    WatchedShow {
        anilist_id: id,
        title: format!("Show {id}"),
        aliases: vec!["Alt".into()],
        auto_follow: true,
        series_id: None,
        service: Some("Crunchyroll".into()),
        poster_url: None,
    }
}

fn watch(on: bool) -> CalendarWatch {
    CalendarWatch {
        shows: vec![show(1), show(2)],
        anilist_enabled: on,
        hidden_series: Vec::new(),
    }
}

fn damaged_copies(dir: &std::path::Path, stem: &str) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&format!("{stem}.unreadable"))
        })
        .count()
}

#[test]
fn watch_missing_file_is_default_off() {
    let store = Store::open(fresh_dir()).unwrap();
    let w = store.load_calendar_watch().unwrap();
    assert!(w.shows.is_empty());
    assert!(!w.anilist_enabled);
}

#[test]
fn watch_round_trips_and_keeps_bak() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_calendar_watch(&watch(true)).unwrap();
    assert_eq!(store.load_calendar_watch().unwrap(), watch(true));
    store.save_calendar_watch(&watch(false)).unwrap();
    assert_eq!(store.load_calendar_watch().unwrap(), watch(false));
    assert!(dir.join("calendar_watch.json.bak").exists());
}

#[test]
fn watch_old_file_without_flag_defaults_off() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(dir.join("calendar_watch.json"), br#"{"shows":[]}"#).unwrap();
    assert!(!store.load_calendar_watch().unwrap().anilist_enabled);
}

#[test]
fn watch_corrupt_without_bak_is_reported_and_untouched() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    std::fs::write(dir.join("calendar_watch.json"), b"{broken").unwrap();
    assert!(matches!(
        store.load_calendar_watch(),
        Err(StoreError::Corrupt { .. })
    ));
    assert_eq!(
        std::fs::read(dir.join("calendar_watch.json")).unwrap(),
        b"{broken"
    );
}

#[test]
fn watch_corrupt_main_recovers_from_bak_without_rewriting() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_calendar_watch(&watch(true)).unwrap();
    store.save_calendar_watch(&watch(true)).unwrap();
    std::fs::write(dir.join("calendar_watch.json"), b"{broken").unwrap();
    // The shows come back, but AniList stays off: the spare copy may be from
    // before it was turned off.
    assert_eq!(store.load_calendar_watch().unwrap(), watch(false));
    assert_eq!(
        std::fs::read(dir.join("calendar_watch.json")).unwrap(),
        b"{broken"
    );
}

#[test]
fn watch_save_over_corrupt_keeps_a_copy_and_good_bak() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_calendar_watch(&watch(true)).unwrap();
    store.save_calendar_watch(&watch(true)).unwrap();
    std::fs::write(dir.join("calendar_watch.json"), b"{broken").unwrap();
    store.save_calendar_watch(&watch(false)).unwrap();
    assert_eq!(damaged_copies(&dir, "calendar_watch"), 1);
    assert_eq!(store.load_calendar_watch().unwrap(), watch(false));
    let bak: CalendarWatch =
        serde_json::from_slice(&std::fs::read(dir.join("calendar_watch.json.bak")).unwrap())
            .unwrap();
    assert_eq!(bak, watch(true));
}

#[test]
fn cache_round_trip_missing_and_corrupt() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    assert_eq!(
        store.load_calendar_cache().unwrap(),
        CalendarCache::default()
    );
    let cache = CalendarCache {
        episodes: vec![AiringEpisode {
            anilist_id: 1,
            episode: 2,
            air_unix: 3,
        }],
        seasonal: vec![AnilistShow {
            anilist_id: 1,
            title: "T".into(),
            aliases: vec![],
            episodes_total: Some(12),
            services: vec!["Netflix".into()],
            poster_url: None,
        }],
        fetched_at: 99,
    };
    store.save_calendar_cache(&cache).unwrap();
    assert_eq!(store.load_calendar_cache().unwrap(), cache);
    std::fs::write(dir.join("calendar_cache.json"), b"nope").unwrap();
    assert!(matches!(
        store.load_calendar_cache(),
        Err(StoreError::Corrupt { .. })
    ));
    assert_eq!(
        std::fs::read(dir.join("calendar_cache.json")).unwrap(),
        b"nope"
    );
}

#[test]
fn backup_carries_calendar_watch_but_not_cache() {
    let src_dir = fresh_dir();
    let src = Store::open(&src_dir).unwrap();
    src.save_calendar_watch(&watch(true)).unwrap();
    src.save_calendar_cache(&CalendarCache {
        fetched_at: 5,
        ..Default::default()
    })
    .unwrap();
    let b = backup::create(&src, 10).unwrap();
    assert_eq!(b.calendar_watch, Some(watch(true)));
    let json = backup::to_json(&b).unwrap();
    assert!(!json.contains("fetched_at"));

    let dst_dir = fresh_dir();
    let dst = Store::open(&dst_dir).unwrap();
    backup::restore(&dst, &backup::parse(&json).unwrap()).unwrap();
    assert_eq!(dst.load_calendar_watch().unwrap(), watch(true));
    assert!(!dst_dir.join("calendar_cache.json").exists());
}

#[test]
fn old_backup_without_calendar_keeps_current_shows() {
    let src = Store::open(fresh_dir()).unwrap();
    let mut b = backup::create(&src, 10).unwrap();
    b.calendar_watch = None;
    let mut v: serde_json::Value = serde_json::from_str(&backup::to_json(&b).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("calendar_watch");
    let old = backup::parse(&v.to_string()).unwrap();
    assert_eq!(old.calendar_watch, None);

    let dst = Store::open(fresh_dir()).unwrap();
    dst.save_calendar_watch(&watch(true)).unwrap();
    backup::restore(&dst, &old).unwrap();
    assert_eq!(dst.load_calendar_watch().unwrap(), watch(true));
}
