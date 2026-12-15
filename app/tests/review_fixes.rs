use pixeltorrent::commands::{
    add_summary, apply_settings, percent_decode, priority_order, save_settings, staged_add_options,
    torrent_name_from_url, SettingsInput,
};
use pixeltorrent::engine::{
    data_folder_name, Backend, Engine, EngineCaps, EngineError, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::{Settings, Store};
use pixeltorrent::trackers;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-review-test-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn percent_decode_keeps_malformed_escapes_and_never_panics() {
    assert_eq!(percent_decode("%4"), "%4");
    assert_eq!(percent_decode("%"), "%");
    assert_eq!(percent_decode("a%4"), "a%4");
    assert_eq!(percent_decode("a%"), "a%");
    assert_eq!(percent_decode("%zz"), "%zz");
    assert_eq!(percent_decode("%41%42"), "AB");
    assert_eq!(percent_decode("My+Show%20S01%2FPlus"), "My+Show S01/Plus");
}

#[test]
fn add_summary_handles_magnet_dn_and_file_paths() {
    assert_eq!(
        add_summary(
            "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&dn=My+Show%20S01",
            false
        ),
        "My Show S01"
    );
    // Truncated trailing escape from a feed title must not panic.
    let s = add_summary(
        "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&dn=a%4",
        false,
    );
    assert!(s.ends_with("a%4") || s.starts_with("a%4"), "got {s:?}");
    assert_eq!(add_summary("/tmp/dir/file.torrent", true), "file.torrent");
    assert_eq!(add_summary("C:\\tmp\\file.torrent", true), "file.torrent");
}

#[test]
fn torrent_name_from_url_takes_last_segment() {
    assert_eq!(
        torrent_name_from_url("https://x.test/a/My%20Torrent.torrent?passkey=1"),
        "My Torrent.torrent"
    );
    assert_eq!(torrent_name_from_url("https://x.test/"), "download.torrent");
    assert_eq!(torrent_name_from_url("https://x.test/%4"), "%4");
}

#[test]
fn data_folder_name_is_one_safe_path_component() {
    assert_eq!(data_folder_name("My/Show: S01?", "aa"), "My_Show_ S01_");
    assert_eq!(data_folder_name("  spaced  ", "aa"), "spaced");
    assert_eq!(data_folder_name("name...", "aa"), "name");
    assert_eq!(
        data_folder_name("Ubuntu 24.04.iso", "aa"),
        "Ubuntu 24.04.iso"
    );
    for bad in ["", "..", ".", "CON", "con.txt", "nul ", "a/b"] {
        let out = data_folder_name(bad, "abcdef0123456789");
        assert_ne!(out, bad, "input {bad:?}");
    }
    assert_eq!(data_folder_name("..", "abcdef0123456789"), "_abcdef012345");
    assert_eq!(data_folder_name("CON", "abcdef0123456789"), "_abcdef012345");
    // No separators survive, whatever the input.
    let out = data_folder_name("a\\b/c:d*e?f\"g<h>i|j\u{7}k", "aa");
    assert!(!out.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
    assert!(!out.chars().any(|c| c.is_control()));
    let long = "x".repeat(300);
    assert!(data_folder_name(&long, "aa").chars().count() <= 120);
}

fn listed(index: usize, path: &str) -> ListedFile {
    ListedFile {
        index,
        path: path.to_owned(),
        len: 1,
    }
}

#[test]
fn priority_order_puts_high_first_then_filename() {
    let files = vec![
        listed(0, "b.mkv"),
        listed(1, "a.mkv"),
        listed(2, "c.mkv"),
        listed(3, "d.mkv"),
    ];
    let checked = [true, true, false, true];
    let priority = [0u8, 2, 1, 0];
    assert_eq!(priority_order(&files, &checked, &priority), vec![1, 0, 3]);
}

#[test]
fn staged_add_options_maps_dialog_state_to_engine_options() {
    let files = vec![listed(0, "a.mkv"), listed(1, "b.mkv")];
    // Everything checked and normal priority: plain start.
    let opts = staged_add_options(&files, &[true, true], &[1, 1], true);
    assert!(opts.paused);
    assert_eq!(opts.only_files, None);
    assert_eq!(opts.priorities, None);
    // Partial selection with one high-priority file.
    let opts = staged_add_options(&files, &[false, true], &[1, 2], false);
    assert!(!opts.paused);
    assert_eq!(opts.only_files, Some(HashSet::from([1])));
    assert_eq!(opts.priorities, Some(vec![1]));
}

#[derive(Clone, Default)]
struct CapsBackend {
    caps: Arc<Mutex<Vec<(u32, u32)>>>,
}

impl Backend for CapsBackend {
    type Handle = usize;

    fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        self.caps.lock().unwrap().push((down_kbps, up_kbps));
    }

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        Ok(0)
    }

    fn restore_torrent(&mut self, _id: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        Ok(0)
    }

    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}

    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}

    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        None
    }

    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_only_files(&mut self, _handle: &usize, _only: &HashSet<usize>) {}

    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        Vec::new()
    }
}

fn valid_input() -> SettingsInput {
    SettingsInput {
        poll_secs: "120".to_owned(),
        save_path: "C:/downloads".to_owned(),
        down_cap: "250".to_owned(),
        up_cap: "40".to_owned(),
        share_ratio: "1.5".to_owned(),
        tracker_url: trackers::DEFAULT_TRACKER_LIST_URL.to_owned(),
        save_in_folder: true,
        listen_port: "0".to_owned(),
        upnp_enabled: false,
        natpmp_enabled: false,
        proxy_url: String::new(),
        proxy_all: true,
        blocklist_enabled: false,
        blocklist_path: String::new(),
        blocklist_url: String::new(),
        geoip_enabled: false,
        geoip_db_path: String::new(),
    }
}

#[test]
fn apply_settings_parses_applies_and_rejects_bad_input() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let backend = CapsBackend::default();
    let caps = backend.caps.clone();
    let caps_cfg = EngineCaps {
        per_torrent: 10,
        total: 10,
        max_active: 1,
    };
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps_cfg);
    let saved = apply_settings(&mut engine, &store, &valid_input()).unwrap();
    assert_eq!(saved.poll_secs, 120);
    assert_eq!(saved.save_path, "C:/downloads");
    assert_eq!(saved.down_cap_kbps, 250);
    assert_eq!(saved.up_cap_kbps, 40);
    assert_eq!(saved.share_ratio, 1.5);
    assert_eq!(store.load_settings().unwrap().poll_secs, 120);
    assert_eq!(*caps.lock().unwrap(), vec![(250, 40)]);
    assert_eq!(engine.share_ratio(), 1.5);
    assert!(saved.ui.save_in_folder);

    let mut bad = valid_input();
    bad.poll_secs = "abc".to_owned();
    let err = apply_settings(&mut engine, &store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("poll-secs"));
    let mut range = valid_input();
    range.poll_secs = "10".to_owned();
    assert_eq!(
        apply_settings(&mut engine, &store, &range)
            .unwrap_err()
            .code,
        "bad_settings"
    );
    // Errors leave stored settings and live caps untouched.
    let after = store.load_settings().unwrap();
    assert_eq!(after.poll_secs, 120);
    assert_eq!(after.save_path, "C:/downloads");
    assert_eq!(caps.lock().unwrap().len(), 1);

    let mut flat = valid_input();
    flat.save_in_folder = false;
    let off = apply_settings(&mut engine, &store, &flat).unwrap();
    assert!(!off.ui.save_in_folder);
    assert!(!store.load_settings().unwrap().ui.save_in_folder);
}

fn settings(updated_at: u64) -> Settings {
    Settings {
        trackers_updated_at: updated_at,
        ..Settings::default()
    }
}

#[test]
fn tracker_stale_gate_backoff_and_reset() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings(0)).unwrap();
    let t0 = 1_000_000_000;
    assert_eq!(
        trackers::stale_url(&store, t0).unwrap().as_deref(),
        Some(trackers::DEFAULT_TRACKER_LIST_URL)
    );
    assert_eq!(trackers::record_failure(&store, t0).unwrap(), 300);
    // Inside the backoff window the network call is skipped.
    assert_eq!(trackers::stale_url(&store, t0 + 299).unwrap(), None);
    assert!(trackers::stale_url(&store, t0 + 300).unwrap().is_some());
    // Second failure doubles the delay.
    assert_eq!(trackers::record_failure(&store, t0 + 300).unwrap(), 600);
    assert_eq!(trackers::stale_url(&store, t0 + 899).unwrap(), None);

    let raw = b"# comment\nudp://tracker.test:80/announce\nudp://tracker.test:80/announce\n";
    let fetched_at = t0 + 5_000;
    assert_eq!(trackers::apply_fetch(&store, raw, fetched_at).unwrap(), 1);
    let saved = store.load_settings().unwrap();
    assert_eq!(saved.trackers_updated_at, fetched_at);
    assert_eq!(saved.trackers_failures, 0);
    assert_eq!(saved.trackers_retry_at, 0);
    let stored = |store: &Store| {
        let raw = store.load_trackers().unwrap().unwrap_or_default();
        trackers::parse_tracker_list(&raw)
    };
    assert_eq!(
        stored(&store),
        vec!["udp://tracker.test:80/announce".to_owned()]
    );
    assert_eq!(trackers::stale_url(&store, fetched_at).unwrap(), None);
    assert!(
        trackers::stale_url(&store, fetched_at + trackers::UPDATE_INTERVAL_SECS)
            .unwrap()
            .is_some()
    );

    // A list that parses to nothing keeps the old list and counts as failure.
    let err = trackers::apply_fetch(&store, b"# only comments\n", fetched_at + 1).unwrap_err();
    assert!(err.contains("parsed to nothing"), "err: {err}");
    assert_eq!(
        stored(&store),
        vec!["udp://tracker.test:80/announce".to_owned()]
    );
    let saved = store.load_settings().unwrap();
    assert_eq!(saved.trackers_updated_at, fetched_at);
    assert_eq!(saved.trackers_failures, 0);
    // Callers record the failed attempt, which backs off the next try.
    assert_eq!(
        trackers::record_failure(&store, fetched_at + 1).unwrap(),
        300
    );
    let saved = store.load_settings().unwrap();
    assert_eq!(saved.trackers_failures, 1);
    assert_eq!(saved.trackers_retry_at, fetched_at + 1 + 300);
    assert_eq!(
        trackers::stale_url(&store, fetched_at + 1 + 299).unwrap(),
        None
    );
}

#[test]
fn settings_reject_bad_proxy_blocklist_and_geoip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let base = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let err = save_settings(
        &store,
        &Settings {
            proxy_url: "ftp://proxy:21".into(),
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("proxy_url"), "{}", err.message);

    // An HTTP proxy cannot carry peer traffic, so route-all is rejected.
    let err = save_settings(
        &store,
        &Settings {
            proxy_url: "http://proxy:8080".into(),
            proxy_all: true,
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("proxy_url"), "{}", err.message);
    // ...but HTTP-only proxying of trackers/feeds is allowed without route-all.
    save_settings(
        &store,
        &Settings {
            proxy_url: "http://proxy:8080".into(),
            proxy_all: false,
            ..base.clone()
        },
    )
    .unwrap();

    let err = save_settings(
        &store,
        &Settings {
            blocklist_enabled: true,
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("blocklist"), "{}", err.message);

    let err = save_settings(
        &store,
        &Settings {
            blocklist_enabled: true,
            blocklist_url: "file:///x".into(),
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("blocklist_url"), "{}", err.message);

    let err = save_settings(
        &store,
        &Settings {
            blocklist_enabled: true,
            blocklist_path: dir.join("missing.txt").to_string_lossy().into_owned(),
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("blocklist_path"), "{}", err.message);

    let err = save_settings(
        &store,
        &Settings {
            geoip_enabled: true,
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("geoip_db_path"), "{}", err.message);

    let err = save_settings(
        &store,
        &Settings {
            geoip_enabled: true,
            geoip_db_path: dir.join("missing.mmdb").to_string_lossy().into_owned(),
            ..base.clone()
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("geoip_db_path"), "{}", err.message);

    // Local blocklist and GeoIP files that exist pass validation.
    let bl = dir.join("block.txt");
    std::fs::write(&bl, "10.0.0.0/8\n").unwrap();
    let db = dir.join("country.mmdb");
    std::fs::write(&db, b"x").unwrap();
    save_settings(
        &store,
        &Settings {
            blocklist_enabled: true,
            blocklist_path: bl.to_string_lossy().into_owned(),
            geoip_enabled: true,
            geoip_db_path: db.to_string_lossy().into_owned(),
            ..base
        },
    )
    .unwrap();
}

#[test]
fn apply_settings_roundtrips_networking_fields() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut engine = Engine::new(
        CapsBackend::default(),
        Store::open(&dir).unwrap(),
        EngineCaps {
            per_torrent: 10,
            total: 10,
            max_active: 1,
        },
    );
    let mut input = valid_input();
    input.listen_port = "51413".into();
    input.upnp_enabled = true;
    input.natpmp_enabled = true;
    input.proxy_url = "socks5h://user:pass@127.0.0.1:1080".into();
    input.proxy_all = true;
    input.blocklist_enabled = true;
    input.blocklist_url = "https://example.test/blocklist.gz".into();
    input.geoip_enabled = false;
    let saved = apply_settings(&mut engine, &store, &input).unwrap();
    assert_eq!(saved.listen_port, 51413);
    assert!(saved.upnp_enabled && saved.natpmp_enabled);
    assert_eq!(saved.proxy_url, "socks5h://user:pass@127.0.0.1:1080");
    assert_eq!(saved.blocklist_url, "https://example.test/blocklist.gz");
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.listen_port, 51413);
    assert_eq!(loaded.blocklist_url, "https://example.test/blocklist.gz");

    let mut bad = valid_input();
    bad.listen_port = "70000".into();
    let err = apply_settings(&mut engine, &store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("listen_port"));
    // Failed apply leaves the previously saved proxy/port intact.
    let after = store.load_settings().unwrap();
    assert_eq!(after.listen_port, 51413);
    assert_eq!(after.proxy_url, "socks5h://user:pass@127.0.0.1:1080");
}
