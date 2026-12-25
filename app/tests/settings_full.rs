#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    apply_settings, effective_caps, save_settings, save_speed_presets, toggle_speed_mode,
    SettingsInput,
};
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, JobState, TorrentStats};
use pixeltorrent::store::{ContentLayout, Settings, Store};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(900);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-settings-test-{}-{id}",
        std::process::id()
    ));
    temp::prepare(&dir);
    dir
}

fn valid_settings(dir: &std::path::Path) -> Settings {
    Settings {
        save_path: dir.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn full_input(save_path: &str) -> SettingsInput {
    SettingsInput {
        poll_secs: "300".into(),
        save_path: save_path.into(),
        down_cap: "0".into(),
        up_cap: "0".into(),
        alt_down_cap: "100".into(),
        alt_up_cap: "50".into(),
        speed_reduced: false,
        per_torrent_cap: "50".into(),
        total_cap: "200".into(),
        max_active: "5".into(),
        share_ratio: "0".into(),
        seed_time_mins: "0".into(),
        seed_remove: false,
        listen_enabled: true,
        listen_port: "0".into(),
        upnp: false,
        ipv4_only: false,
        utp_enabled: false,
        dht_enabled: true,
        lsd_enabled: true,
        disable_trackers: false,
        tracker_interval_secs: "0".into(),
        blocklist_url: String::new(),
        natpmp_enabled: false,
        proxy_url: String::new(),
        proxy_all: true,
        vpn_only: false,
        vpn_adapter: String::new(),
        vpn_pause_feeds: true,
        blocklist_enabled: false,
        blocklist_path: String::new(),
        geoip_enabled: false,
        geoip_db_path: String::new(),
        start_paused: false,
        tracker_url: "https://example.com/trackers.txt".into(),
        content_layout: "subfolder".into(),
    }
}

#[test]
fn legacy_settings_load_with_new_defaults() {
    let dir = fresh_dir();
    std::fs::write(
        dir.join("settings.json"),
        br#"{"per_torrent_cap":50,"total_cap":200,"max_active":5,"save_path":"","poll_secs":300}"#,
    )
    .unwrap();
    let s = Store::open(&dir).unwrap().load_settings().unwrap();
    assert!(!s.speed_reduced);
    assert_eq!(s.alt_down_cap_kbps, 0);
    assert_eq!(s.alt_up_cap_kbps, 0);
    assert!(s.enable_incoming);
    assert_eq!(s.listen_port, 0);
    assert!(!s.upnp);
    assert!(!s.ipv4_only);
    assert!(!s.utp_enabled);
    assert!(s.dht_enabled);
    assert!(s.lsd_enabled);
    assert!(!s.disable_trackers);
    assert_eq!(s.tracker_interval_secs, 0);
    assert!(s.blocklist_url.is_empty());
    assert_eq!(s.seed_time_mins, 0);
    assert!(!s.seed_remove);
    assert!(!s.start_paused);
}

#[test]
fn new_fields_round_trip() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let s = Settings {
        save_path: dir.to_string_lossy().into_owned(),
        alt_down_cap_kbps: 100,
        alt_up_cap_kbps: 50,
        speed_reduced: true,
        enable_incoming: false,
        listen_port: 6881,
        upnp: true,
        ipv4_only: true,
        utp_enabled: true,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        tracker_interval_secs: 120,
        blocklist_url: "https://example.com/block.txt".into(),
        seed_time_mins: 90,
        seed_remove: true,
        start_paused: true,
        ..Default::default()
    };
    store.save_settings(&s).unwrap();
    assert_eq!(store.load_settings().unwrap(), s);
}

#[test]
fn validation_boundaries() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let good = valid_settings(&dir);
    save_settings(&store, &good).unwrap();

    let cases = [
        (
            Settings {
                alt_down_cap_kbps: 1_000_001,
                ..good.clone()
            },
            "Reduced mode download limit",
        ),
        (
            Settings {
                alt_up_cap_kbps: 1_000_001,
                ..good.clone()
            },
            "Reduced mode upload limit",
        ),
        (
            Settings {
                seed_time_mins: 525_601,
                ..good.clone()
            },
            "Seed time goal",
        ),
        (
            Settings {
                tracker_interval_secs: 30,
                ..good.clone()
            },
            "Tracker interval",
        ),
        (
            Settings {
                blocklist_enabled: true,
                blocklist_url: "not a url".into(),
                ..good.clone()
            },
            "Blocklist URL",
        ),
    ];
    for (bad, field) in cases {
        let err = save_settings(&store, &bad).unwrap_err();
        assert_eq!(err.code, "bad_settings", "field {field}");
        assert!(
            err.message.starts_with(field),
            "field {field}: {}",
            err.message
        );
    }

    // Edges pass: max alt caps, max seed time, min interval, blocklist set.
    let mut ok = good.clone();
    ok.alt_down_cap_kbps = 1_000_000;
    ok.alt_up_cap_kbps = 1_000_000;
    ok.seed_time_mins = 525_600;
    ok.tracker_interval_secs = 60;
    ok.blocklist_enabled = true;
    ok.blocklist_url = "https://example.com/block.txt".into();
    save_settings(&store, &ok).unwrap();
}

#[test]
fn preset_toggle_chooses_correct_limits() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut s = valid_settings(&dir);
    s.down_cap_kbps = 1000;
    s.up_cap_kbps = 500;
    s.alt_down_cap_kbps = 100;
    s.alt_up_cap_kbps = 50;
    store.save_settings(&s).unwrap();

    assert_eq!(effective_caps(&s), (1000, 500));
    let store = std::sync::Mutex::new(store);
    let flipped = toggle_speed_mode(store.lock().unwrap()).unwrap();
    assert!(flipped.speed_reduced);
    assert_eq!(effective_caps(&flipped), (100, 50));
    let back = toggle_speed_mode(store.lock().unwrap()).unwrap();
    assert!(!back.speed_reduced);
    assert_eq!(effective_caps(&back), (1000, 500));
}

#[test]
fn toggle_speed_mode_ignores_legacy_out_of_range_field() {
    let dir = fresh_dir();
    // Legacy settings with an out-of-range field full validation rejects.
    std::fs::write(
        dir.join("settings.json"),
        format!(
            r#"{{"per_torrent_cap":9999,"total_cap":200,"max_active":5,"save_path":{},"poll_secs":300}}"#,
            serde_json::to_string(&dir.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    let store = std::sync::Mutex::new(Store::open(&dir).unwrap());
    let flipped = toggle_speed_mode(store.lock().unwrap()).unwrap();
    assert!(flipped.speed_reduced);
    assert_eq!(
        store
            .lock()
            .unwrap()
            .load_settings()
            .unwrap()
            .per_torrent_cap,
        9999
    );
    assert!(store.lock().unwrap().load_settings().unwrap().speed_reduced);
}

#[test]
fn preset_save_parses_and_validates() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_settings(&valid_settings(&dir)).unwrap();
    let s = save_speed_presets(&store, "1000", "500", "100", "50").unwrap();
    assert_eq!((s.down_cap_kbps, s.up_cap_kbps), (1000, 500));
    assert_eq!((s.alt_down_cap_kbps, s.alt_up_cap_kbps), (100, 50));
    assert_eq!(
        save_speed_presets(&store, "1000", "500", "oops", "50")
            .unwrap_err()
            .code,
        "bad_settings"
    );
    assert_eq!(
        save_speed_presets(&store, "1000", "500", "2000000", "50")
            .unwrap_err()
            .code,
        "bad_settings"
    );
}

/// Backend recording the live calls `apply_settings` makes.
#[derive(Default)]
struct RecBackend {
    caps: RefCell<(u32, u32)>,
    tracker_opts: RefCell<(bool, u64)>,
    size: u64,
    downloaded: u64,
    uploaded: u64,
}

impl Backend for RecBackend {
    type Handle = usize;
    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        Ok(0)
    }
    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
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
    fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        *self.caps.borrow_mut() = (down_kbps, up_kbps);
    }
    fn set_tracker_add_options(&self, disable: bool, interval_secs: u64) {
        *self.tracker_opts.borrow_mut() = (disable, interval_secs);
    }
    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_list(&self, _handle: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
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
    fn resolve_files(
        &self,
        _link: &str,
    ) -> Result<Vec<pixeltorrent::peersession::ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats {
            size_bytes: self.size,
            downloaded_bytes: self.downloaded,
            ..Default::default()
        }
    }
    fn session_uploaded(&self, _handle: &usize) -> u64 {
        self.uploaded
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn peer_rows(&self, _handle: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }
}

#[test]
fn apply_settings_applies_live_effects() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_settings(&valid_settings(&dir)).unwrap();
    let mut engine = Engine::new(
        RecBackend::default(),
        store.clone(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    let save = dir.to_string_lossy().into_owned();
    let mut input = full_input(&save);
    input.per_torrent_cap = "10".into();
    input.total_cap = "40".into();
    input.max_active = "2".into();
    input.seed_time_mins = "30".into();
    input.seed_remove = true;
    input.disable_trackers = true;
    input.tracker_interval_secs = "120".into();
    let s = apply_settings(&mut engine, &store, &input).unwrap();
    assert_eq!(s.per_torrent_cap, 10);
    assert_eq!(s.seed_time_mins, 30);
    assert!(s.seed_remove);
    // Normal mode applies the normal preset (0/0 here).
    assert_eq!(*engine.backend().caps.borrow(), (0, 0));
    assert_eq!(*engine.backend().tracker_opts.borrow(), (true, 120));

    // Reduced mode applies the alt preset to the backend.
    let mut reduced = full_input(&save);
    reduced.speed_reduced = true;
    let s = apply_settings(&mut engine, &store, &reduced).unwrap();
    assert!(s.speed_reduced);
    assert_eq!(*engine.backend().caps.borrow(), (100, 50));

    // Content layout default round-trips through the settings page.
    let mut flat = full_input(&save);
    flat.content_layout = "no_subfolder".into();
    let s = apply_settings(&mut engine, &store, &flat).unwrap();
    assert_eq!(s.ui.layout(), ContentLayout::NoSubfolder);
    assert_eq!(
        store.load_settings().unwrap().ui.layout(),
        ContentLayout::NoSubfolder
    );

    // Bad values leave stored settings untouched.
    let mut bad = full_input(&save);
    bad.max_active = "99".into();
    assert_eq!(
        apply_settings(&mut engine, &store, &bad).unwrap_err().code,
        "bad_settings"
    );
    assert_eq!(store.load_settings().unwrap().max_active, 5);
}

#[test]
fn set_caps_admits_waiting_jobs() {
    let dir = fresh_dir();
    let engine_caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 1,
    };
    let mut engine = Engine::new(
        RecBackend::default(),
        Store::open(&dir).unwrap(),
        engine_caps,
    );
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    engine.add("bb".into(), "b".into(), String::new()).unwrap();
    assert_eq!(engine.jobs()[0].state, JobState::Active);
    assert_eq!(engine.jobs()[1].state, JobState::Queued);
    engine.set_caps(EngineCaps {
        max_active: 2,
        ..engine_caps
    });
    assert!(engine.jobs().iter().all(|j| j.state == JobState::Active));
}

#[test]
fn seed_goal_remove_action_drops_finished_job() {
    let dir = fresh_dir();
    let mut engine = Engine::new(
        RecBackend {
            size: 100,
            downloaded: 100,
            uploaded: 250,
            ..Default::default()
        },
        Store::open(&dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine.set_seeding(2.0, 0, true);
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    engine.tick();
    assert!(engine.jobs().is_empty());
}

#[test]
fn completed_at_survives_reload_and_second_done() {
    let dir = fresh_dir();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let backend = || RecBackend {
        size: 100,
        downloaded: 100,
        ..Default::default()
    };
    // Older resume already carrying a completion time under the old name.
    let store = Store::open(&dir).unwrap();
    std::fs::write(
        dir.join("resumes").join("aa.json"),
        br#"{"name":"a","backend":{"t":1},"uploaded_total":200,"added_at":1000,"done_at":12345}"#,
    )
    .unwrap();
    let mut engine = Engine::new(backend(), store, caps);
    engine.load_resumes().unwrap();
    engine.tick(); // Queued -> Active -> Done again; must keep 12345.
    assert_eq!(engine.jobs()[0].state, JobState::Done);
    engine.save_all().unwrap();
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("resumes").join("aa.json")).unwrap())
            .unwrap();
    assert_eq!(file["completed_at"], 12345);

    // A fresh job without a completion time still records one.
    engine.add("bb".into(), "b".into(), String::new()).unwrap();
    engine.tick();
    engine.save_all().unwrap();
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("resumes").join("bb.json")).unwrap())
            .unwrap();
    assert!(file["completed_at"].as_u64().is_some_and(|t| t > 0));
}

#[test]
fn seed_time_goal_fires_on_measured_seeding_ticks() {
    let dir = fresh_dir();
    let mut engine = Engine::new(
        RecBackend {
            size: 100,
            downloaded: 100,
            ..Default::default()
        },
        Store::open(&dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine.set_seeding(0.0, 2, false);
    engine.add("aa".into(), "a".into(), String::new()).unwrap();
    engine.tick_elapsed(1);
    assert_eq!(engine.jobs()[0].state, JobState::Done);
    engine.take_completions();
    engine.tick_elapsed(1);
    assert_eq!(engine.jobs()[0].state, JobState::Paused);
}
