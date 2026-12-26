#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    add_summary, apply_settings, percent_decode, priority_order, save_settings, staged_add_options,
    torrent_label, torrent_name_from_url, SettingsInput,
};
use pixeltorrent::engine::{
    data_folder_name, AddOptions, Backend, Engine, EngineCaps, EngineError, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::store::ContentLayout;
use pixeltorrent::store::{Settings, Store};
use pixeltorrent::trackers;
use std::collections::{HashMap, HashSet};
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
    temp::prepare(&dir);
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
fn a_downloaded_torrent_is_called_by_its_own_name() {
    let link = "https://x.test/get.php?id=5";
    let bytes = b"d4:infod6:lengthi1e4:name7:My Show12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
    assert_eq!(torrent_label(link, bytes), "My Show");
    assert_eq!(torrent_label(link, b"<html>"), "get.php");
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
        alt_down_cap: "0".to_owned(),
        alt_up_cap: "0".to_owned(),
        speed_reduced: false,
        per_torrent_cap: "10".to_owned(),
        total_cap: "10".to_owned(),
        max_active: "1".to_owned(),
        share_ratio: "1.5".to_owned(),
        seed_time_mins: "0".to_owned(),
        seed_remove: false,
        listen_enabled: false,
        listen_port: "0".to_owned(),
        upnp: false,
        ipv4_only: false,
        utp_enabled: true,
        dht_enabled: true,
        lsd_enabled: true,
        disable_trackers: false,
        tracker_interval_secs: "0".to_owned(),
        blocklist_url: String::new(),
        start_paused: false,
        tracker_url: trackers::DEFAULT_TRACKER_LIST_URL.to_owned(),
        content_layout: "subfolder".to_owned(),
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
    assert_eq!(saved.ui.layout(), ContentLayout::Subfolder);

    let mut bad = valid_input();
    bad.poll_secs = "abc".to_owned();
    let err = apply_settings(&mut engine, &store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("Check feeds every"));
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
    flat.content_layout = "no-subfolder".to_owned();
    let off = apply_settings(&mut engine, &store, &flat).unwrap();
    assert_eq!(off.ui.layout(), ContentLayout::NoSubfolder);
    assert_eq!(
        store.load_settings().unwrap().ui.layout(),
        ContentLayout::NoSubfolder
    );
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
fn tracker_fetch_discards_result_when_url_changed() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    store.save_settings(&settings(0)).unwrap();
    let old_url = trackers::DEFAULT_TRACKER_LIST_URL;
    let mut changed = store.load_settings().unwrap();
    changed.tracker_list_url = "https://example.test/new-trackers.txt".to_owned();
    store.save_settings(&changed).unwrap();

    let raw = b"udp://tracker.test:80/announce\n";
    assert_eq!(
        trackers::apply_fetch_if_url(&store, old_url, raw, 50_000).unwrap(),
        None
    );
    let saved = store.load_settings().unwrap();
    assert_eq!(saved.trackers_updated_at, 0);
    assert!(store.load_trackers().unwrap().is_none());

    assert_eq!(
        trackers::record_failure_if_url(&store, old_url, 50_000).unwrap(),
        None
    );
    let saved = store.load_settings().unwrap();
    assert_eq!(saved.trackers_failures, 0);
    assert_eq!(saved.trackers_retry_at, 0);
}

// --- RSS/layout review fixes: smallest regression net for findings 1-11. ---

use pixeltorrent::commands::{self, RuleInput};
use pixeltorrent::peersession::Source;
use pixeltorrent::rules::{self, DownloadRule};
use pixeltorrent::store::Feed;

fn single_named_bytes(name: &str) -> Vec<u8> {
    // Single-piece torrent: pieces field is 20 zero bytes, then the dict
    // and outer-dict ends (same shape as the peersession fixtures).
    let mut v = format!(
        "d8:announce0:4:infod6:lengthi1e4:name{}:{name}12:piece lengthi16384e6:pieces20:",
        name.len()
    )
    .into_bytes();
    v.extend_from_slice(&[0u8; 20]);
    v.extend_from_slice(b"ee");
    v
}

fn single_bytes() -> Vec<u8> {
    single_named_bytes("x.txt")
}

fn multi_bytes() -> Vec<u8> {
    let mut v = b"d8:announce0:4:infod5:filesld6:lengthi10e4:pathl5:a.txteed6:lengthi20e4:pathl5:b.txteee4:name4:mult12:piece lengthi16384e6:pieces20:".to_vec();
    v.extend_from_slice(&[0u8; 20]);
    v.extend_from_slice(b"ee");
    v
}

#[derive(Default)]
struct SrcBackend {
    sources: HashMap<String, Vec<u8>>,
    specs: Vec<(String, pixeltorrent::engine::AddSpec)>,
    next: usize,
    removed: usize,
}

impl SrcBackend {
    fn remember(&mut self, id: &str, bytes: Vec<u8>) {
        let enc = pixeltorrent::peersession::encode_source(&Source::TorrentBytes { bytes });
        self.sources.insert(id.to_owned(), enc);
    }
}

impl Backend for SrcBackend {
    type Handle = usize;
    fn configure_add(&mut self, infohash: &str, spec: &pixeltorrent::engine::AddSpec) {
        self.specs.push((infohash.to_owned(), spec.clone()));
    }
    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let h = self.next;
        self.next += 1;
        Ok(h)
    }
    fn restore_torrent(&mut self, _id: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(_id)
    }
    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        self.removed += 1;
        Ok(())
    }
    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}
    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}
    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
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
        br#"{"t":1}"#.to_vec()
    }
}

fn caps10() -> EngineCaps {
    EngineCaps {
        per_torrent: 10,
        total: 100,
        max_active: 10,
    }
}

fn id_for(n: u8) -> String {
    format!("{:040x}", n)
}

#[test]
fn original_layout_folder_follows_file_count() {
    let dir = fresh_dir();
    let mut backend = SrcBackend::default();
    backend.remember(&id_for(1), single_bytes());
    backend.remember(&id_for(2), multi_bytes());
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps10());
    for (n, name) in [(1u8, "single"), (2u8, "Some Show")] {
        engine
            .add_with_options(
                id_for(n),
                name.to_owned(),
                String::new(),
                AddOptions {
                    layout: ContentLayout::Original,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let specs = &engine.backend().specs;
    assert_eq!(specs.len(), 2);
    // Single-file Original stays flat at the save root.
    assert_eq!(specs[0].1.folder, "");
    // Multi-file Original gets a real folder (torrent root name).
    assert_eq!(specs[1].1.folder, data_folder_name("Some Show", &id_for(2)));
}

#[test]
fn original_layout_survives_save_restart_resolve() {
    let dir = fresh_dir();
    let cases = [
        (ContentLayout::Original, single_bytes(), ""),
        (ContentLayout::Subfolder, single_bytes(), "sub"),
        (ContentLayout::NoSubfolder, multi_bytes(), "flat"),
        (ContentLayout::NoSubfolder, single_bytes(), "flat1"),
        (ContentLayout::Subfolder, multi_bytes(), "subm"),
    ];
    {
        let backend = SrcBackend::default();
        let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps10());
        for (i, (layout, bytes, name)) in cases.iter().enumerate() {
            let id = id_for(10 + i as u8);
            engine.backend_mut().remember(&id, bytes.clone());
            engine
                .add_with_options(
                    id,
                    name.to_string(),
                    String::new(),
                    AddOptions {
                        layout: *layout,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        // Multi-file Original (index 5 below is added separately).
        let multi_id = id_for(20);
        engine.backend_mut().remember(&multi_id, multi_bytes());
        engine
            .add_with_options(
                multi_id,
                "Some Show".to_owned(),
                String::new(),
                AddOptions {
                    layout: ContentLayout::Original,
                    ..Default::default()
                },
            )
            .unwrap();
        engine.save_all().unwrap();
    }
    // Restart with the same sources available and admit everything.
    let mut backend = SrcBackend::default();
    for (i, (_, bytes, _)) in cases.iter().enumerate() {
        backend.remember(&id_for(10 + i as u8), bytes.clone());
    }
    backend.remember(&id_for(20), multi_bytes());
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps10());
    let warnings = engine.load_resumes().unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let specs: HashMap<_, _> = engine
        .backend()
        .specs
        .iter()
        .map(|(id, s)| (id.clone(), s.folder.clone()))
        .collect();
    assert_eq!(specs[&id_for(10)], "");
    // A second flat job sharing the save root moves into a suffixed folder.
    assert!(
        specs[&id_for(13)].starts_with("flat1 ["),
        "{:?}",
        specs[&id_for(13)]
    );
    assert_eq!(
        specs[&id_for(20)],
        data_folder_name("Some Show", &id_for(20))
    );
    // Resolve points at the right place: flat at root, folders joined.
    assert_eq!(
        pixeltorrent::engine::content_dir("/save", &specs[&id_for(10)]),
        "/save"
    );
    let expected = std::path::Path::new("/save")
        .join(&specs[&id_for(20)])
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        pixeltorrent::engine::content_dir("/save", &specs[&id_for(20)]),
        expected
    );
}

#[test]
fn restored_flat_jobs_keep_destination_when_sources_unknown() {
    let dir = fresh_dir();
    {
        let mut backend = SrcBackend::default();
        backend.remember(&id_for(70), single_named_bytes("Alpha.mkv"));
        backend.remember(&id_for(71), single_named_bytes("Beta.mkv"));
        let store = Store::open(&dir).unwrap();
        store
            .save_settings(&Settings {
                save_path: dir.join("save").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .unwrap();
        let mut engine = Engine::new(backend, store, caps10());
        for (n, name) in [(70u8, "Alpha"), (71u8, "Beta")] {
            engine
                .add_with_options(
                    id_for(n),
                    name.to_owned(),
                    String::new(),
                    AddOptions {
                        layout: ContentLayout::Original,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        engine.save_all().unwrap();
    }
    // Restart with no remembered sources: restore_torrent only fills them as
    // jobs are admitted, so the guard runs while file lists are still unknown.
    let mut engine = Engine::new(SrcBackend::default(), Store::open(&dir).unwrap(), caps10());
    let warnings = engine.load_resumes().unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let specs = &engine.backend().specs;
    assert_eq!(specs.len(), 2, "{specs:?}");
    for (id, spec) in specs {
        assert_eq!(spec.folder, "", "{id} was renamed on restore");
    }
    for id in [id_for(70), id_for(71)] {
        let raw = std::fs::read(dir.join("resumes").join(format!("{id}.json"))).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(value["folder"].as_str(), Some(""));
        assert_eq!(value["layout"].as_str(), Some("original"));
    }
}

#[test]
fn unknown_flat_file_lists_do_not_collide_on_save_root() {
    let dir = fresh_dir();
    let mut engine = Engine::new(SrcBackend::default(), Store::open(&dir).unwrap(), caps10());
    for (n, name) in [(80u8, "alpha.mkv"), (81u8, "beta.mkv")] {
        engine
            .add_with_options(
                id_for(n),
                name.to_owned(),
                String::new(),
                AddOptions {
                    layout: ContentLayout::NoSubfolder,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let folders: Vec<String> = engine
        .backend()
        .specs
        .iter()
        .map(|(_, spec)| spec.folder.clone())
        .collect();
    assert_eq!(folders, vec![".".to_owned(), ".".to_owned()]);
}

#[test]
fn normalized_collisions_and_disjoint_flat_files() {
    let dir = fresh_dir();
    let mut backend = SrcBackend::default();
    backend.remember(&id_for(50), single_bytes());
    backend.remember(&id_for(51), single_named_bytes("X.TXT"));
    backend.remember(&id_for(52), single_named_bytes("notes.txt"));
    let mut engine = Engine::new(backend, Store::open(&dir).unwrap(), caps10());
    for (n, name) in [
        (50u8, "first"),
        (51u8, "second"),
        (52u8, "third"),
        (60u8, "Show"),
        (61u8, "show"),
    ] {
        let layout = if n >= 60 {
            ContentLayout::Subfolder
        } else {
            ContentLayout::NoSubfolder
        };
        engine
            .add_with_options(
                id_for(n),
                name.to_owned(),
                String::new(),
                AddOptions {
                    layout,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let specs: HashMap<_, _> = engine
        .backend()
        .specs
        .iter()
        .map(|(id, spec)| (id.clone(), spec.folder.clone()))
        .collect();
    assert_eq!(specs[&id_for(50)], ".");
    assert_eq!(specs[&id_for(52)], ".");
    assert_eq!(specs[&id_for(60)], "Show");
    #[cfg(any(windows, target_os = "macos"))]
    {
        assert!(
            specs[&id_for(51)].starts_with("second ["),
            "{:?}",
            specs[&id_for(51)]
        );
        assert!(
            specs[&id_for(61)].starts_with("show ["),
            "{:?}",
            specs[&id_for(61)]
        );
    }
    #[cfg(target_os = "linux")]
    {
        assert_eq!(specs[&id_for(51)], ".");
        assert_eq!(specs[&id_for(61)], "show");
    }
}

#[test]
fn remove_keeps_job_when_folder_delete_refused() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let save = dir.join("save");
    std::fs::create_dir_all(&save).unwrap();
    let mut engine = Engine::new(SrcBackend::default(), store, caps10());
    // An unsafe folder override (parent dir) reaches the job through
    // import; deleting with data must refuse BEFORE the backend handle
    // goes away, keeping the job retryable.
    engine
        .add_import(
            id_for(30),
            "Legacy".to_owned(),
            save.to_string_lossy().into_owned(),
            Some("..".to_owned()),
            false,
            false,
        )
        .unwrap();
    let err = engine.remove(&id_for(30), true).unwrap_err();
    assert!(err.to_string().contains("refusing"), "got {err:?}");
    // The job (and its backend torrent) must survive a refused delete.
    assert_eq!(engine.jobs().len(), 1);
    assert_eq!(engine.backend().removed, 0);
}

#[test]
fn qbimport_empty_folder_is_flat_nosubfolder() {
    let dir = fresh_dir();
    let mut engine = Engine::new(SrcBackend::default(), Store::open(&dir).unwrap(), caps10());
    engine
        .add_import(
            id_for(40),
            "Name".to_owned(),
            String::new(),
            Some("".to_owned()),
            false,
            false,
        )
        .unwrap();
    assert_eq!(engine.backend().specs[0].1.folder, ".");
}

#[test]
fn bad_rule_input_rejected_for_episodes_and_quality() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut input = RuleInput {
        name: "r".to_owned(),
        episodes: "bogus!!".to_owned(),
        enabled: true,
        ..Default::default()
    };
    let err = commands::add_rule(&store, &input).unwrap_err();
    assert_eq!(err.code, "bad_rule");
    input.episodes = String::new();
    input.min_quality = "BluRay".to_owned();
    let err = commands::add_rule(&store, &input).unwrap_err();
    assert_eq!(err.code, "bad_rule");
}

#[test]
fn rule_migration_runs_once_clears_fields_and_stops_fallback() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let mut feed = Feed::new("https://example.com/rss", "My Show");
    feed.must = "1080p".to_owned();
    store.add_feed(&feed).unwrap();
    assert_eq!(commands::migrate_feed_rules(&store).unwrap(), 1);
    assert_eq!(commands::migrate_feed_rules(&store).unwrap(), 0);
    let feeds = store.load_feeds().unwrap();
    let cleared = feeds.iter().find(|f| f.id == feed.id).unwrap();
    assert!(cleared.filter.is_empty() && cleared.must.is_empty());
    // Disabling the migrated rule must not resurrect legacy matching.
    let rules = store.load_rules().unwrap();
    assert_eq!(rules.len(), 1);
    commands::toggle_rule(&store, &rules[0].id, false).unwrap();
    let rules = store.load_rules().unwrap();
    struct FakeHttp {
        body: String,
    }
    impl pixeltorrent::rss::Http for FakeHttp {
        fn fetch(&self, _url: &str) -> Result<String, String> {
            Ok(self.body.clone())
        }
    }
    let link = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let body = format!(
        "<rss version=\"2.0\"><channel><title>t</title><item><guid>{link}</guid><title>My Show 1080p</title><link>{link}</link></item></channel></rss>"
    );
    let http = FakeHttp { body };
    let results = pixeltorrent::rss::fetch_all_with_rules(&http, &feeds, &rules, 1_800_000_000);
    assert!(results[0].as_ref().unwrap().fresh.is_empty());
    // And a second migration must not resurrect the deleted rule.
    commands::remove_rule(&store, &rules[0].id).unwrap();
    assert_eq!(commands::migrate_feed_rules(&store).unwrap(), 0);
    assert!(store.load_rules().unwrap().is_empty());
}

#[test]
fn ignore_days_skips_recent_rule_matches() {
    let mut rule = DownloadRule::new("show");
    rule.show = "show".to_owned();
    rule.ignore_days = 7;
    assert!(rules::rule_due(&rule, 1_800_000_000));
    rule.last_matched_at = Some(1_800_000_000);
    assert!(
        rules::matching_rule_due(&[rule.clone()], "f", "Show S01E01", 1_800_000_000 + 100)
            .is_none()
    );
    assert!(rules::matching_rule_due(
        &[rule.clone()],
        "f",
        "Show S01E01",
        1_800_000_000 + 7 * 86400 + 1
    )
    .is_some());
}

#[test]
fn rule_save_dir_prefers_matched_rule() {
    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let settings = store.load_settings().unwrap();
    let mut rule = DownloadRule::new("r");
    rule.rule_dir = "/shows".to_owned();
    assert_eq!(commands::rule_save_dir(&settings, Some(&rule)), "/shows");
    assert_eq!(commands::rule_save_dir(&settings, None), settings.save_path);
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
    assert!(err.message.contains("Proxy"), "{}", err.message);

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
    assert!(err.message.contains("Proxy"), "{}", err.message);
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
    assert!(err.message.contains("Blocklist URL"), "{}", err.message);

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
    assert!(
        err.message.contains("Blocklist file or URL"),
        "{}",
        err.message
    );

    // An empty path means the built-in database.
    save_settings(
        &store,
        &Settings {
            geoip_enabled: true,
            ..base.clone()
        },
    )
    .unwrap();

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
    assert!(
        err.message.contains("GeoIP database path"),
        "{}",
        err.message
    );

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
    input.upnp = true;
    input.natpmp_enabled = true;
    input.proxy_url = "socks5h://user:pass@127.0.0.1:1080".into();
    input.proxy_all = true;
    input.blocklist_enabled = true;
    input.blocklist_url = "https://example.test/blocklist.gz".into();
    input.geoip_enabled = false;
    let saved = apply_settings(&mut engine, &store, &input).unwrap();
    assert_eq!(saved.listen_port, 51413);
    assert!(saved.upnp && saved.natpmp_enabled);
    assert_eq!(saved.proxy_url, "socks5h://user:pass@127.0.0.1:1080");
    assert_eq!(saved.blocklist_url, "https://example.test/blocklist.gz");
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.listen_port, 51413);
    assert_eq!(loaded.blocklist_url, "https://example.test/blocklist.gz");

    let mut bad = valid_input();
    bad.listen_port = "70000".into();
    let err = apply_settings(&mut engine, &store, &bad).unwrap_err();
    assert_eq!(err.code, "bad_settings");
    assert!(err.message.contains("Listen port"));
    // Failed apply leaves the previously saved proxy/port intact.
    let after = store.load_settings().unwrap();
    assert_eq!(after.listen_port, 51413);
    assert_eq!(after.proxy_url, "socks5h://user:pass@127.0.0.1:1080");
}
