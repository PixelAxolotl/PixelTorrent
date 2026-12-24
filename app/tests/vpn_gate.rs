#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands;
use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::ListedFile;
use pixeltorrent::rss::{AppHttp, HttpBinding, RealHttp};
use pixeltorrent::store::{Settings, Store};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-vpn-gate-{}-{id}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct FakeBackend {
    next: usize,
}

impl Backend for FakeBackend {
    type Handle = usize;
    fn add_torrent(&mut self, _: &str) -> Result<usize, EngineError> {
        self.next += 1;
        Ok(self.next)
    }
    fn restore_torrent(&mut self, infohash: &str, _: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }
    fn pause_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn resume_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn remove_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _: &usize, _: u32) {}
    fn set_output_dir(&mut self, _: &str, _: String) {}
    fn source_data(&self, _: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_list(&self, _: &usize) -> Option<Vec<ListedFile>> {
        None
    }
    fn current_only(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _: &usize, _: &HashSet<usize>) {}
    fn current_priorities(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _: &usize, _: &[usize]) {}
    fn resolve_files(&self, _: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn peer_rows(&self, _: &usize) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _: &usize) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _: &usize) -> u64 {
        0
    }
    fn stats(&self, _: &usize) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, _: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
    fn configure_add(&mut self, _: &str, _: &AddSpec) {}
}

fn engine(max_active: u32) -> (Engine<FakeBackend>, Arc<AtomicBool>) {
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active,
    };
    let mut e = Engine::new(
        FakeBackend::default(),
        Store::open(fresh_dir()).unwrap(),
        caps,
    );
    let gate = Arc::new(AtomicBool::new(true));
    e.set_network_gate(gate.clone());
    (e, gate)
}

fn add(e: &mut Engine<FakeBackend>, id: &str) {
    e.add(id.into(), id.to_owned(), String::new()).unwrap();
}

fn state(e: &Engine<FakeBackend>, id: &str) -> JobState {
    e.jobs().into_iter().find(|j| j.id == id).unwrap().state
}

#[test]
fn closed_gate_keeps_new_jobs_queued() {
    let (mut e, gate) = engine(3);
    gate.store(false, Ordering::SeqCst);
    add(&mut e, "aa");
    add(&mut e, "bb");
    assert_eq!(state(&e, "aa"), JobState::Queued);
    assert_eq!(state(&e, "bb"), JobState::Queued);
    e.tick();
    assert_eq!(state(&e, "aa"), JobState::Queued);
    // Opening the gate and a tick admits them.
    gate.store(true, Ordering::SeqCst);
    e.tick();
    assert_eq!(state(&e, "aa"), JobState::Active);
    assert_eq!(state(&e, "bb"), JobState::Active);
}

#[test]
fn explicit_resume_and_force_start_are_refused_while_closed() {
    let (mut e, gate) = engine(1);
    add(&mut e, "aa");
    e.pause("aa").unwrap();
    gate.store(false, Ordering::SeqCst);
    let err = e.resume("aa").unwrap_err();
    assert!(matches!(err, EngineError::NetworkDown));
    assert_eq!(err.to_string(), "waiting for VPN");
    assert!(matches!(e.force_start("aa"), Err(EngineError::NetworkDown)));
    assert_eq!(state(&e, "aa"), JobState::Paused);
    gate.store(true, Ordering::SeqCst);
    e.resume("aa").unwrap();
    assert_eq!(state(&e, "aa"), JobState::Active);
}

#[test]
fn queue_promotion_waits_for_the_gate() {
    let (mut e, gate) = engine(1);
    add(&mut e, "aa");
    add(&mut e, "bb");
    assert_eq!(state(&e, "bb"), JobState::Queued);
    gate.store(false, Ordering::SeqCst);
    e.pause("aa").unwrap();
    assert_eq!(
        state(&e, "bb"),
        JobState::Queued,
        "slot freed but gate closed"
    );
}

#[test]
fn pause_for_vpn_and_resume_only_what_it_paused() {
    let (mut e, gate) = engine(2);
    add(&mut e, "aa"); // active
    add(&mut e, "bb"); // active
    add(&mut e, "cc"); // queued
    add(&mut e, "dd"); // queued
    e.pause("bb").unwrap(); // the user paused it ("cc" takes its slot)
    assert_eq!(state(&e, "bb"), JobState::Paused);
    gate.store(false, Ordering::SeqCst);
    assert_eq!(e.pause_for_vpn(), 3);
    for id in ["aa", "bb", "cc", "dd"] {
        assert_eq!(state(&e, id), JobState::Paused, "{id}");
    }
    // Still down: nothing comes back.
    assert_eq!(e.resume_after_vpn(), 0);
    gate.store(true, Ordering::SeqCst);
    assert_eq!(e.resume_after_vpn(), 3);
    assert_eq!(state(&e, "bb"), JobState::Paused, "user's pause is kept");
    let running = ["aa", "cc", "dd"]
        .iter()
        .filter(|id| state(&e, id) == JobState::Active)
        .count();
    assert_eq!(running, 2, "max_active still holds");
    assert_eq!(e.resume_after_vpn(), 0, "list was consumed");
}

#[test]
fn http_gate_blocks_fetches_without_network() {
    let mut http = RealHttp::with_options(None, Some("127.0.0.1".parse().unwrap())).unwrap();
    let gate = Arc::new(AtomicBool::new(false));
    http.set_network_gate(gate);
    // The URL is never contacted: the closed gate answers first.
    assert_eq!(
        http.fetch_bytes("http://127.0.0.1:9/feed.xml").unwrap_err(),
        "waiting for VPN"
    );
    assert_eq!(
        http.fetch_torrent("http://127.0.0.1:9/a.torrent")
            .unwrap_err()
            .message,
        "waiting for VPN"
    );
}

#[test]
fn settings_default_and_old_files_load() {
    let s = Settings::default();
    assert!(!s.vpn_only);
    assert!(s.vpn_adapter.is_empty());
    assert!(s.vpn_pause_feeds);
    let json = serde_json::to_string(&s).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let map = value.as_object_mut().unwrap();
    map.remove("vpn_only");
    map.remove("vpn_adapter");
    map.remove("vpn_pause_feeds");
    let back: Settings = serde_json::from_value(value).unwrap();
    assert!(!back.vpn_only);
}

use pixeltorrent::instance;
use pixeltorrent::peersession::SessionConfig;
use pixeltorrent::vpn::{
    self, Action, Adapter, PendingRestart, Resolution, RestartStep, VpnEvent, VpnGuard,
};

fn engine_in(dir: &std::path::Path) -> (Engine<FakeBackend>, Arc<AtomicBool>) {
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut e = Engine::new(FakeBackend::default(), Store::open(dir).unwrap(), caps);
    let gate = Arc::new(AtomicBool::new(true));
    e.set_network_gate(gate.clone());
    (e, gate)
}

fn adapter(name: &str, index: u32, ip: &str) -> Adapter {
    Adapter {
        name: name.to_owned(),
        up: !ip.is_empty(),
        index,
        addrs: ip.parse().into_iter().collect(),
        vpn_like: vpn::looks_like_vpn(name),
    }
}

/// A drop, then a restart of the app: exactly the jobs the VPN paused come
/// back, once the VPN is there.
#[test]
fn vpn_paused_jobs_survive_a_restart() {
    let dir = fresh_dir();
    {
        let (mut e, gate) = engine_in(&dir);
        add(&mut e, "aa");
        add(&mut e, "bb");
        add(&mut e, "cc");
        e.pause("bb").unwrap();
        gate.store(false, Ordering::SeqCst);
        assert_eq!(vpn::apply_event(&mut e, &VpnEvent::Dropped), Action::Paused);
        // The user's own pause while the VPN is down wins.
        e.pause("cc").unwrap();
        e.save_all().unwrap();
    }
    // Started while the VPN is still away: nothing moves, the list stays.
    {
        let (mut e, gate) = engine_in(&dir);
        gate.store(false, Ordering::SeqCst);
        e.load_resumes().unwrap();
        assert_eq!(e.resume_after_vpn(), 0);
        assert_eq!(state(&e, "aa"), JobState::Paused);
    }
    {
        let (mut e, _gate) = engine_in(&dir);
        e.load_resumes().unwrap();
        assert_eq!(e.resume_after_vpn(), 1);
        assert_ne!(state(&e, "aa"), JobState::Paused);
        assert_eq!(state(&e, "bb"), JobState::Paused);
        assert_eq!(state(&e, "cc"), JobState::Paused);
    }
    assert!(!dir.join("vpn-paused.json").exists());
}

#[test]
fn events_map_to_actions() {
    let (mut e, gate) = engine(3);
    add(&mut e, "aa");
    gate.store(false, Ordering::SeqCst);
    vpn::apply_event(&mut e, &VpnEvent::Dropped);
    let moved = VpnEvent::Restored {
        same_interface: false,
    };
    assert_eq!(vpn::apply_event(&mut e, &moved), Action::Restart);
    assert_eq!(state(&e, "aa"), JobState::Paused);
    assert_eq!(
        vpn::apply_event(&mut e, &VpnEvent::Waiting),
        Action::Waiting
    );
    gate.store(true, Ordering::SeqCst);
    let same = VpnEvent::Restored {
        same_interface: true,
    };
    assert_eq!(vpn::apply_event(&mut e, &same), Action::Resumed);
    assert_eq!(state(&e, "aa"), JobState::Active);
}

#[test]
fn automatic_restarts_are_limited() {
    let store = Store::open(fresh_dir()).unwrap();
    for now in [1000, 1100, 1200] {
        assert!(vpn::record_restart(&store, now));
    }
    assert!(!vpn::record_restart(&store, 1300));
    // The first one is ten minutes old.
    assert!(vpn::record_restart(&store, 1601));
}

#[test]
fn a_new_address_on_the_same_interface_needs_a_restart() {
    let mut guard = VpnGuard::bound(&adapter("wg0", 7, "10.0.0.2"));
    let moved = Resolution::Found(adapter("wg0", 7, "10.0.0.9"));
    assert!(guard.observe(&moved).is_empty());
    assert_eq!(guard.observe(&moved), [VpnEvent::Dropped]);
    assert!(guard.observe(&moved).is_empty());
    assert_eq!(
        guard.observe(&moved),
        [VpnEvent::Restored {
            same_interface: false
        }]
    );
}

#[test]
fn a_bind_failure_starts_offline() {
    let res = Resolution::Found(adapter("Mullvad", 7, "10.0.0.2"));
    let config = SessionConfig {
        upnp: true,
        natpmp: true,
        ..Default::default()
    };
    let mut seen = Vec::new();
    let usable = |_: &Adapter| Err("bind refused".to_owned());
    let (offline, guard, problem) = vpn::start_session(config.clone(), &res, usable, |c| {
        seen.push((c.bind_device.clone(), c.offline, c.upnp || c.natpmp));
        Ok(c.offline)
    })
    .unwrap();
    assert!(offline && !guard.is_open());
    assert!(problem.unwrap().contains("bind refused"));
    assert_eq!(seen, [(None, true, false)]);
    // No adapter: one offline start, and its error is not retried.
    let mut tries = 0;
    let failed = vpn::start_session::<()>(config, &Resolution::NoneFound, usable, |_| {
        tries += 1;
        Err("disk".to_owned())
    });
    assert!(failed.is_err());
    assert_eq!(tries, 1);
}

#[test]
fn adapter_list_and_http_address() {
    let list = [
        adapter("Ethernet", 1, "192.168.1.5"),
        adapter("Mullvad", 7, "10.0.0.2"),
    ];
    let choices = vpn::adapter_choices("ProtonVPN", &list);
    let labels: Vec<&str> = choices.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Auto-detect VPN",
            "Mullvad",
            "Ethernet",
            "ProtonVPN (not connected)"
        ]
    );
    assert_eq!(vpn::choice_index("mullvad", &choices), Some(1));
    assert_eq!(vpn::choice_index("", &choices), Some(0));

    let res = Resolution::Found(list[1].clone());
    let binding = Some(HttpBinding {
        interface: "Mullvad".to_owned(),
        addr: "10.0.0.2".parse().unwrap(),
    });
    assert_eq!(vpn::http_binding(&res, None), binding);
    assert_eq!(
        vpn::http_binding(&res, Some("socks5://10.1.1.1:1080")),
        binding
    );
    assert_eq!(
        vpn::http_binding(&res, Some("socks5://127.0.0.1:1080")),
        None
    );
    assert_eq!(vpn::http_binding(&Resolution::NoneFound, None), None);
}

#[test]
fn restart_arguments_drop_links_and_keep_the_window_state() {
    let args: Vec<String> = [
        "magnet:?xt=urn:btih:abc",
        "--screenshots",
        "--minimized",
        "--other",
        "a.torrent",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(instance::restart_args(&args, false), ["--other"]);
    assert_eq!(
        instance::restart_args(&args, true),
        ["--other", "--minimized"]
    );
}

/// An engine whose disk and backend can be made to fail.
#[derive(Clone, Default)]
struct Faults {
    stop: Arc<AtomicBool>,
    resume: Arc<AtomicBool>,
    paused: Arc<AtomicU64>,
}

struct FaultyBackend {
    inner: FakeBackend,
    faults: Faults,
}

impl Backend for FaultyBackend {
    type Handle = usize;
    fn add_torrent(&mut self, id: &str) -> Result<usize, EngineError> {
        self.inner.add_torrent(id)
    }
    fn restore_torrent(&mut self, id: &str, data: &[u8]) -> Result<usize, EngineError> {
        self.inner.restore_torrent(id, data)
    }
    fn pause_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        if self.faults.stop.load(Ordering::SeqCst) {
            return Err(EngineError::Backend("stop failed".to_owned()));
        }
        self.faults.paused.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn resume_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        if self.faults.resume.load(Ordering::SeqCst) {
            return Err(EngineError::Backend("resume failed".to_owned()));
        }
        Ok(())
    }
    fn remove_torrent(&mut self, _: &usize) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_peer_limit(&mut self, _: &usize, _: u32) {}
    fn set_output_dir(&mut self, _: &str, _: String) {}
    fn source_data(&self, id: &str) -> Option<Vec<u8>> {
        self.inner.source_data(id)
    }
    fn file_list(&self, _: &usize) -> Option<Vec<ListedFile>> {
        None
    }
    fn current_only(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _: &usize, _: &HashSet<usize>) {}
    fn current_priorities(&self, _: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_file_priorities(&mut self, _: &usize, _: &[usize]) {}
    fn resolve_files(&self, id: &str) -> Result<Vec<ListedFile>, EngineError> {
        self.inner.resolve_files(id)
    }
    fn peer_rows(&self, _: &usize) -> Vec<PeerRow> {
        Vec::new()
    }
    fn file_progress(&self, _: &usize) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _: &usize) -> u64 {
        0
    }
    fn stats(&self, _: &usize) -> TorrentStats {
        TorrentStats::default()
    }
    fn resume_data(&self, handle: &usize) -> Vec<u8> {
        self.inner.resume_data(handle)
    }
    fn configure_add(&mut self, _: &str, _: &AddSpec) {}
}

fn faulty(dir: &std::path::Path) -> (Engine<FaultyBackend>, Arc<AtomicBool>, Faults) {
    let faults = Faults::default();
    let backend = FaultyBackend {
        inner: FakeBackend::default(),
        faults: faults.clone(),
    };
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut e = Engine::new(backend, Store::open(dir).unwrap(), caps);
    let gate = Arc::new(AtomicBool::new(true));
    e.set_network_gate(gate.clone());
    (e, gate, faults)
}

fn job<B: Backend>(e: &Engine<B>, id: &str) -> pixeltorrent::engine::Job {
    e.jobs().into_iter().find(|j| j.id == id).unwrap()
}

/// Make every resume write fail: a folder stands where the files go.
fn break_resume_writes(dir: &std::path::Path) {
    let resume = dir.join("resumes");
    let _ = std::fs::remove_dir_all(&resume);
    std::fs::write(&resume, b"not a folder").unwrap();
}

#[test]
fn a_failing_disk_does_not_keep_a_torrent_running() {
    let dir = fresh_dir();
    let (mut e, gate, faults) = faulty(&dir);
    e.add("aa".into(), "aa".into(), String::new()).unwrap();
    e.add("bb".into(), "bb".into(), String::new()).unwrap();
    break_resume_writes(&dir);
    gate.store(false, Ordering::SeqCst);
    // The user's own pause while the VPN is down stops first.
    assert!(e.pause("aa").is_err());
    assert_eq!(job(&e, "aa").state, JobState::Paused);
    assert_eq!(e.pause_for_vpn(), 1);
    assert_eq!(job(&e, "bb").state, JobState::Paused);
    assert_eq!(faults.paused.load(Ordering::SeqCst), 2);
}

#[test]
fn a_failed_stop_is_tried_again_while_the_vpn_is_down() {
    let (mut e, gate, faults) = faulty(&fresh_dir());
    e.add("aa".into(), "aa".into(), String::new()).unwrap();
    faults.stop.store(true, Ordering::SeqCst);
    gate.store(false, Ordering::SeqCst);
    assert_eq!(e.pause_for_vpn(), 0);
    e.tick();
    assert_eq!(job(&e, "aa").state, JobState::Active);
    faults.stop.store(false, Ordering::SeqCst);
    e.tick();
    assert!(job(&e, "aa").waits_for_vpn());
    gate.store(true, Ordering::SeqCst);
    assert_eq!(e.resume_after_vpn(), 1);
    assert_eq!(job(&e, "aa").state, JobState::Active);
}

#[test]
fn a_job_that_fails_to_resume_stays_listed() {
    let dir = fresh_dir();
    let (mut e, gate, _faults) = faulty(&dir);
    e.add("aa".into(), "aa".into(), String::new()).unwrap();
    gate.store(false, Ordering::SeqCst);
    e.pause_for_vpn();
    gate.store(true, Ordering::SeqCst);
    break_resume_writes(&dir);
    assert_eq!(e.resume_after_vpn(), 0);
    let listed = std::fs::read_to_string(dir.join("vpn-paused.json")).unwrap();
    assert!(listed.contains("\"aa\""), "{listed}");
}

#[test]
fn removing_a_job_drops_it_from_the_vpn_list() {
    let dir = fresh_dir();
    let (mut e, gate) = engine_in(&dir);
    add(&mut e, "aa");
    gate.store(false, Ordering::SeqCst);
    e.pause_for_vpn();
    let _ = e.remove_begin("aa", false).unwrap();
    assert!(Store::open(&dir).unwrap().load_vpn_paused().is_empty());
}

#[test]
fn force_start_survives_a_vpn_pause_and_restart() {
    let dir = fresh_dir();
    {
        let (mut e, gate) = engine_in(&dir);
        add(&mut e, "aa");
        e.force_start("aa").unwrap();
        gate.store(false, Ordering::SeqCst);
        e.pause_for_vpn();
        assert!(e.is_forced("aa"));
        e.save_all().unwrap();
    }
    let (mut e, gate) = engine_in(&dir);
    gate.store(false, Ordering::SeqCst);
    e.load_resumes().unwrap();
    assert!(e.is_forced("aa"));
    gate.store(true, Ordering::SeqCst);
    assert_eq!(e.resume_after_vpn(), 1);
    assert!(e.is_forced("aa"));
    assert_eq!(state(&e, "aa"), JobState::Active);
}

#[test]
fn pausing_a_waiting_job_makes_it_the_users_pause() {
    let dir = fresh_dir();
    let (mut e, gate) = engine_in(&dir);
    add(&mut e, "aa");
    add(&mut e, "bb");
    gate.store(false, Ordering::SeqCst);
    e.pause_for_vpn();
    assert!(job(&e, "aa").waits_for_vpn());
    assert!(!job(&e, "aa").is_user_paused() && job(&e, "aa").can_stop());

    e.pause("aa").unwrap();
    assert!(job(&e, "aa").is_user_paused());
    // Tray "Pause all" takes the one still waiting.
    assert!(!commands::all_jobs_paused(&e.jobs()));
    commands::toggle_pause_all(&mut e).unwrap();
    assert!(job(&e, "bb").is_user_paused());
    // "Resume all" says why nothing starts.
    let err = commands::toggle_pause_all(&mut e).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.message.as_str()),
        ("network_down", "waiting for VPN")
    );
    gate.store(true, Ordering::SeqCst);
    assert_eq!(e.resume_after_vpn(), 0);
    assert_eq!(state(&e, "aa"), JobState::Paused);
}

#[test]
fn a_pending_restart_waits_for_the_limit() {
    let store = Store::open(fresh_dir()).unwrap();
    let pending = PendingRestart::default();
    assert_eq!(pending.step(&store, 1000), RestartStep::Wait);
    for now in [1000, 1100, 1200] {
        pending.request();
        assert_eq!(pending.step(&store, now), RestartStep::Restart);
    }
    pending.request();
    assert_eq!(pending.step(&store, 1300), RestartStep::TellUser);
    assert_eq!(pending.step(&store, 1301), RestartStep::Wait);
    assert!(pending.is_pending());
    assert_eq!(pending.step(&store, 1601), RestartStep::Restart);
    assert!(!pending.is_pending());
}

#[test]
fn an_unrelated_start_error_is_not_vpn_trouble() {
    let res = Resolution::Found(adapter("Mullvad", 7, "10.0.0.2"));
    let mut tries = 0;
    let failed = vpn::start_session::<()>(
        SessionConfig::default(),
        &res,
        |_| Ok(()),
        |_| {
            tries += 1;
            Err("address already in use".to_owned())
        },
    );
    assert_eq!(failed.err().unwrap(), "address already in use");
    assert_eq!(tries, 1);
}

#[test]
fn an_unbindable_adapter_does_not_ask_for_restarts_until_it_changes() {
    let same = Resolution::Found(adapter("wg0", 7, "10.0.0.2"));
    let mut guard = VpnGuard::unusable(&adapter("wg0", 7, "10.0.0.2"));
    assert_eq!(guard.observe(&same), [VpnEvent::Waiting]);
    assert!(guard.observe(&same).is_empty());
    let moved = Resolution::Found(adapter("wg0", 9, "10.0.0.2"));
    assert!(guard.observe(&moved).is_empty());
    assert_eq!(
        guard.observe(&moved),
        [VpnEvent::Restored {
            same_interface: false
        }]
    );
}

#[test]
fn binding_is_checked_against_real_adapters() {
    let gone = adapter("pt-no-such0", 99, "10.0.0.2");
    assert!(vpn::check_binding(&gone).is_err());
    #[cfg(target_os = "linux")]
    vpn::check_binding(&adapter("lo", 1, "127.0.0.1")).unwrap();
}

/// A one-answer-per-connection web server on the loopback address.
fn web_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/a", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let _ = stream.read(&mut [0u8; 2048]);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    url
}

#[test]
fn torrent_files_stay_held_when_feeds_are_not() {
    let url = web_server();
    let gate = Arc::new(AtomicBool::new(false));
    let http = AppHttp::new(None, Some((None, gate.clone())), false).unwrap();
    assert_eq!(http.general.fetch_bytes(&url).unwrap(), b"ok");
    assert!(!http.torrents.is_open());
    assert_eq!(
        http.torrents.fetch_bytes(&url).unwrap_err(),
        "waiting for VPN"
    );
    let held = AppHttp::new(None, Some((None, gate)), true).unwrap();
    assert!(!held.general.is_open());
    let off = AppHttp::new(None, None, true).unwrap();
    assert_eq!(off.torrents.fetch_bytes(&url).unwrap(), b"ok");
}

#[cfg(target_os = "linux")]
#[test]
fn http_is_bound_to_the_interface_not_only_the_address() {
    let url = web_server();
    let binding = |interface: &str| HttpBinding {
        interface: interface.to_owned(),
        addr: "127.0.0.1".parse().unwrap(),
    };
    let lo = binding("lo");
    let http = RealHttp::with_binding(None, Some(&lo)).unwrap();
    assert_eq!(http.fetch_bytes(&url).unwrap(), b"ok");
    // The address alone would still reach the server.
    let gone = binding("pt-no-such0");
    let http = RealHttp::with_binding(None, Some(&gone)).unwrap();
    assert!(http.fetch_bytes(&url).is_err());
    let gate = Arc::new(AtomicBool::new(true));
    let app = AppHttp::new(None, Some((Some(&gone), gate)), false).unwrap();
    assert!(app.torrents.fetch_bytes(&url).is_err());
    assert_eq!(app.general.fetch_bytes(&url).unwrap(), b"ok");
}

#[test]
fn a_gated_torrent_fetch_is_not_an_attempt() {
    let url = web_server();
    let gate = Arc::new(AtomicBool::new(false));
    let http = AppHttp::new(None, Some((None, gate.clone())), false).unwrap();
    assert!(http.torrents.fetch_torrent_unless_gated(&url).is_none());
    gate.store(true, Ordering::SeqCst);
    assert_eq!(
        http.torrents.fetch_torrent_unless_gated(&url),
        Some(Ok(b"ok".to_vec()))
    );
}

/// The only test here that sets the process-wide app network.
#[test]
fn library_downloads_use_the_app_proxy() {
    // The server answers whatever is asked of it, so it serves as the proxy.
    let proxy = web_server();
    let proxy = proxy.trim_end_matches("/a");
    pixeltorrent::rss::set_app_network(Some(proxy), None, Arc::new(AtomicBool::new(true)));
    let http = RealHttp::for_app().unwrap();
    assert_eq!(
        http.fetch_bytes("http://pt-no-such-host.invalid/a.torrent")
            .unwrap(),
        b"ok"
    );
}
