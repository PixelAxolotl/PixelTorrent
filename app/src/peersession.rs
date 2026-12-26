use crate::engine::{AddSpec, Backend, EngineError, Snapshot, TorrentStats as EngineStats};
use crate::file_marks::{FileMarks, LiveMarks, MarkedStorageFactory};
use crate::geoip::GeoIp;
use crate::guarded_storage::{Differing, Expect, FileId, GuardedStorageFactory, Refused};
use crate::net::{NatPmpHandle, ProxyPlan};
use crate::own_files::OwnFilesFactory;
use librqbit::storage::StorageFactoryExt;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Settings that shape the librqbit session. `Default` matches the original
/// behaviour: random listen port, DHT/trackers on, no proxy, no blocklist.
#[derive(Clone)]
pub struct SessionConfig {
    /// TCP listen port; 0 asks the OS for a free one.
    pub listen_port: u16,
    /// Accept incoming connections at all (restart-level switch).
    pub enable_incoming: bool,
    /// Ask librqbit to forward the listen port over UPnP.
    pub upnp: bool,
    /// Run the app's own NAT-PMP refresh task.
    pub natpmp: bool,
    /// Only use IPv4 for the listener and peers.
    pub ipv4_only: bool,
    /// Accept uTP connections alongside TCP.
    pub utp_enabled: bool,
    /// Enable DHT peer discovery.
    pub dht_enabled: bool,
    /// Where the DHT keeps its nodes and its port; `None` keeps nothing.
    pub dht_file: Option<PathBuf>,
    /// First nodes to ask; `None` means librqbit's list.
    pub dht_bootstrap: Option<Vec<String>>,
    /// Enable local service discovery.
    pub lsd_enabled: bool,
    /// Never contact trackers for new adds.
    pub disable_trackers: bool,
    /// Forced tracker re-announce interval; 0 means the librqbit default.
    pub tracker_interval_secs: u64,
    /// Per-torrent peer cap.
    pub per_torrent_cap: u32,
    /// Normalized `label:start-end` blocklist file.
    pub blocklist_path: Option<PathBuf>,
    pub proxy: ProxyPlan,
    /// Bind every socket (peers, trackers, DHT, listener) to this network
    /// adapter. The caller resolves it (see `vpn`); `from_settings` does not
    /// touch the OS. Bound by interface at session creation, so a changed
    /// interface needs a restart.
    pub bind_device: Option<String>,
    /// Start with no network at all (like a fail-closed proxy): used when the
    /// VPN kill switch is on and the adapter is not there yet.
    pub offline: bool,
    pub geoip: Option<Arc<GeoIp>>,
    /// Folder for saved have-piece lists. With it, restarting only spot-checks
    /// pieces instead of re-hashing every torrent's data.
    pub fastresume_dir: Option<PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            listen_port: 0,
            enable_incoming: true,
            upnp: false,
            natpmp: false,
            ipv4_only: false,
            utp_enabled: false,
            dht_enabled: true,
            dht_file: None,
            dht_bootstrap: None,
            lsd_enabled: true,
            disable_trackers: false,
            tracker_interval_secs: 0,
            per_torrent_cap: 50,
            blocklist_path: None,
            proxy: ProxyPlan::default(),
            bind_device: None,
            offline: false,
            geoip: None,
            fastresume_dir: None,
        }
    }
}

impl SessionConfig {
    /// Config matching the stored settings. The blocklist path is used as
    /// given; the app startup path prepares (downloads/normalizes) it first.
    pub fn from_settings(settings: &crate::store::Settings) -> Self {
        Self {
            listen_port: settings.listen_port,
            enable_incoming: settings.enable_incoming,
            upnp: settings.upnp,
            natpmp: settings.natpmp_enabled,
            ipv4_only: settings.ipv4_only,
            utp_enabled: settings.utp_enabled,
            dht_enabled: settings.dht_enabled,
            dht_file: None,
            dht_bootstrap: None,
            lsd_enabled: settings.lsd_enabled,
            disable_trackers: settings.disable_trackers,
            tracker_interval_secs: settings.tracker_interval_secs,
            per_torrent_cap: settings.per_torrent_cap,
            blocklist_path: if settings.blocklist_enabled
                && settings.blocklist_url.trim().is_empty()
                && !settings.blocklist_path.trim().is_empty()
            {
                Some(PathBuf::from(settings.blocklist_path.trim()))
            } else {
                None
            },
            proxy: crate::net::proxy_plan(&settings.proxy_url, settings.proxy_all)
                .unwrap_or_default(),
            bind_device: None,
            offline: false,
            geoip: None,
            fastresume_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Source {
    Magnet { link: String },
    TorrentBytes { bytes: Vec<u8> },
}

pub fn encode_source(source: &Source) -> Vec<u8> {
    serde_json::to_vec(source).unwrap_or_else(|_| b"{}".to_vec())
}

pub fn decode_source(bytes: &[u8]) -> Result<Source, String> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ListedFile {
    pub index: usize,
    pub path: String,
    pub len: u64,
}

/// A BEP 47 padding file, `.pad/<size>`. It only lines the next file up with
/// a piece, so the file lists leave it out.
pub fn is_padding_path(path: &str) -> bool {
    let mut parts = path.split(['/', '\\']);
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(".pad"), Some(size), None)
            if !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit())
    )
}

/// Refuse a torrent with a file that would land outside its folder. The engine
/// refuses slashes and `..` in names, but on Windows a name such as `C:x.exe`
/// is a path on that drive, and joining it to a folder drops the folder.
fn check_inside(mut files: impl Iterator<Item = PathBuf>) -> Result<(), String> {
    use std::path::Component;
    let leaves = |path: &PathBuf| {
        path.components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    };
    match files.find(leaves) {
        Some(path) => Err(format!("the file name {path:?} leads out of the folder")),
        None => Ok(()),
    }
}

pub fn list_files_from_bytes(bytes: &[u8]) -> Result<Vec<ListedFile>, String> {
    let meta = librqbit::torrent_from_bytes(bytes).map_err(|e| e.to_string())?;
    let info = meta.info.data.validate().map_err(|e| e.to_string())?;
    check_inside(info.iter_file_details().map(|fd| fd.filename.to_pathbuf()))?;
    Ok(info
        .iter_file_details()
        .enumerate()
        .map(|(index, fd)| ListedFile {
            index,
            path: fd.filename.to_pathbuf().to_string_lossy().into_owned(),
            len: fd.len,
        })
        .collect())
}

/// Whether `id` names this torrent. A hybrid added from a `btmh`-only magnet
/// is listed under its truncated v2 hash, though its own id is the v1 hash.
pub(crate) fn names_torrent<T>(meta: &librqbit::TorrentMetaV1<T>, id: &str) -> bool {
    meta.info_hash.as_string() == id
        || meta
            .info_hash_v2
            .is_some_and(|v2| v2.truncate_for_dht().as_string() == id)
}

/// Port parsed from a peer address key ("ip:port" or "[v6]:port").
/// Returns 0 when the port cannot be parsed.
pub fn peer_port(addr: &str) -> u16 {
    if let Ok(sock) = addr.parse::<std::net::SocketAddr>() {
        return sock.port();
    }
    addr.rsplit(':')
        .next()
        .and_then(|p| p.strip_suffix(']').unwrap_or(p).parse().ok())
        .unwrap_or(0)
}

/// qBittorrent-style flags from a peer's counters: "U" uploaded, "D"
/// downloaded, "I" incoming connection; "—" when nothing applies.
pub fn peer_flags(uploaded_bytes: u64, fetched_bytes: u64, incoming: u32) -> String {
    let mut flags = Vec::new();
    if uploaded_bytes > 0 {
        flags.push("U");
    }
    if fetched_bytes > 0 {
        flags.push("D");
    }
    if incoming > 0 {
        flags.push("I");
    }
    if flags.is_empty() {
        "—".to_owned()
    } else {
        flags.join(" ")
    }
}

/// Protocol label from a tracker URL scheme; "—" when missing/unknown.
pub fn tracker_protocol(url: &str) -> String {
    let scheme = url.split("://").next().unwrap_or("").to_ascii_lowercase();
    match scheme.as_str() {
        "http" => "HTTP",
        "https" => "HTTPS",
        "udp" => "UDP",
        "ws" => "WS",
        "wss" => "WSS",
        _ => "—",
    }
    .to_owned()
}

/// Trackers remembered in a magnet link (`tr=` params, decoded by parse).
pub fn magnet_trackers(link: &str) -> Vec<String> {
    crate::commands::parse_magnet(link)
        .map(|m| m.trackers)
        .unwrap_or_default()
}

/// Trackers from .torrent bytes (announce + announce-list).
pub fn torrent_trackers(bytes: &[u8]) -> Vec<String> {
    let Ok(meta) = librqbit::torrent_from_bytes(bytes) else {
        return Vec::new();
    };
    meta.iter_announce()
        .filter_map(|t| std::str::from_utf8(t.as_ref()).ok())
        .map(|s| s.to_owned())
        .collect()
}

/// Whether the .torrent says it is private (BEP 27).
pub fn torrent_is_private(bytes: &[u8]) -> bool {
    librqbit::torrent_from_bytes(bytes).is_ok_and(|meta| meta.info.data.private)
}

/// Merge source + extra tracker URLs, deduped with sources first (tier 0,
/// extras tier 1), sorted deterministically by tier then URL.
pub fn merge_tracker_urls(source: Vec<String>, extra: Vec<String>) -> Vec<(String, u32)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (urls, tier) in [(source, 0), (extra, 1)] {
        for url in urls {
            let url = url.trim().to_owned();
            if url.is_empty() || !seen.insert(url.clone()) {
                continue;
            }
            out.push((url, tier));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn guard<'a, T>(m: &'a Mutex<T>) -> MutexGuard<'a, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cheap to clone: every field is shared. Clones are used to resolve magnet
/// metadata on background threads without holding the engine lock.
#[derive(Clone)]
pub struct PeerSession {
    rt: Arc<tokio::runtime::Runtime>,
    session: Arc<librqbit::Session>,
    sources: Arc<Mutex<HashMap<String, Source>>>,
    limits: Arc<Mutex<HashMap<String, u32>>>,
    pending_dirs: Arc<Mutex<HashMap<String, String>>>,
    pending_specs: Arc<Mutex<HashMap<String, AddSpec>>>,
    /// Trackers added from a second copy of a torrent.
    extra_trackers: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// One-shot overwrite flags set via `set_import_overwrite`, consumed by
    /// the next `add_torrent` for that infohash.
    pending_overwrite: Arc<Mutex<HashSet<String>>>,
    /// Torrent bytes learned from a list-only resolve, keyed by infohash.
    /// Lets a magnet add start from metadata instead of waiting on the DHT
    /// while the engine lock is held.
    resolved: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    trackers: Arc<Mutex<Vec<String>>>,
    /// Per-add tracker overrides from settings: disable flag plus an
    /// optional forced re-announce interval. Applies to new adds only.
    disable_trackers: Arc<Mutex<bool>>,
    tracker_interval: Arc<Mutex<Option<std::time::Duration>>>,
    default_output: Arc<PathBuf>,
    geoip: Option<Arc<GeoIp>>,
    fastresume_dir: Option<PathBuf>,
    dht_problem: Option<String>,
    utp_problem: Option<String>,
    /// What the guarded storage of each torrent saw since its last start.
    differing: Arc<Mutex<HashMap<String, Differing>>>,
    /// Which files each torrent of the list wrote to or took over.
    marks: Arc<Mutex<HashMap<String, Arc<LiveMarks>>>>,
    natpmp: Arc<Mutex<Option<NatPmpHandle>>>,
    /// `false` while the VPN is down: magnet links are not looked up.
    gate: Arc<AtomicBool>,
}

/// Torrents hash-checked at the same time at startup (librqbit default: 3).
const CONCURRENT_CHECKS: usize = 20;

/// Single builder for the librqbit session options: listener, DHT, LSD,
/// IPv4 and the blocklist only take effect when the session is created
/// (restart); speed caps are applied live right after creation, peer caps
/// via the engine. Under a fail-closed proxy (`proxy.strict`), DHT,
/// trackers, LSD, and incoming listening are all disabled so nothing can
/// reach the network outside the proxy.
fn build_options(config: &SessionConfig) -> librqbit::SessionOptions {
    use std::net::Ipv6Addr;
    let mut opts = librqbit::SessionOptions {
        dht: config.dht_enabled.then(|| librqbit::DhtSessionConfig {
            bootstrap_addrs: config.dht_bootstrap.clone(),
            port: None,
            persistence: config
                .dht_file
                .clone()
                .map(|file| librqbit::dht::DhtPersistenceConfig {
                    config_filename: Some(file),
                    ..Default::default()
                }),
        }),
        disable_trackers: config.disable_trackers,
        peer_limit: Some(config.per_torrent_cap.max(1) as usize),
        // How many torrents may be checked at once. The session's blocking
        // spawner allows 8 concurrent hashers by default, which would cap the
        // checks below this, so it is raised to match.
        concurrent_init_limit: Some(CONCURRENT_CHECKS),
        runtime_worker_threads: Some(CONCURRENT_CHECKS),
        disable_local_service_discovery: !config.lsd_enabled,
        ipv4_only: config.ipv4_only,
        listen: config.enable_incoming.then(|| librqbit::ListenerOptions {
            mode: if config.utp_enabled {
                librqbit::ListenerMode::TcpAndUtp
            } else {
                librqbit::ListenerMode::TcpOnly
            },
            listen_addr: (Ipv6Addr::UNSPECIFIED, config.listen_port).into(),
            enable_upnp_port_forwarding: config.upnp,
            announce_port: (config.listen_port != 0).then_some(config.listen_port),
            ipv4_only: config.ipv4_only,
            ..Default::default()
        }),
        ..Default::default()
    };
    opts.bind_device_name = config.bind_device.clone();
    if config.proxy.strict || config.offline {
        opts.dht = None;
        opts.disable_trackers = true;
        opts.disable_local_service_discovery = true;
        opts.listen = None;
    }
    if config.proxy.is_active() {
        opts.connect = Some(librqbit::ConnectionOptions {
            proxy_url: config.proxy.peer_proxy_url().map(str::to_owned),
            http_proxy_url: config.proxy.http_proxy_url().map(str::to_owned),
            ..Default::default()
        });
    }
    // A prepared normalized file wins; otherwise fall back to the raw URL so
    // a configured remote list still applies.
    if let Some(path) = &config.blocklist_path {
        if let Ok(url) = url::Url::from_file_path(path) {
            opts.blocklist_url = Some(url.to_string());
        }
    }
    opts
}

/// Session-level options from settings (single entry point; the blocklist
/// path is used as stored — startup prepares the normalized copy first).
pub fn session_options_from(settings: &crate::store::Settings) -> librqbit::SessionOptions {
    let mut opts = build_options(&SessionConfig::from_settings(settings));
    if settings.blocklist_enabled
        && opts.blocklist_url.is_none()
        && !settings.blocklist_url.trim().is_empty()
    {
        opts.blocklist_url = Some(settings.blocklist_url.trim().to_owned());
    }
    opts
}

/// The DHT file in the app's own folder. Older versions used the one of librqbit,
/// which every copy shares; `shared` is that one, taken over once.
pub fn own_dht_file(data_dir: &Path, shared: Option<PathBuf>) -> PathBuf {
    let own = data_dir.join("dht.json");
    if let Some(shared) = shared.filter(|shared| shared.exists() && !own.exists()) {
        if let Err(e) = std::fs::copy(&shared, &own) {
            log::warn!("dht: cannot take over {}: {e}", shared.display());
        }
    }
    own
}

/// Whether opening an IPv6 socket failed because the system has no IPv6 (turned
/// off in the kernel or in Windows), and not for a reason that may pass.
fn means_no_ipv6(e: &std::io::Error) -> bool {
    // "Address family not supported by protocol": Linux, macOS, Windows.
    let unsupported = if cfg!(windows) {
        10047
    } else if cfg!(target_os = "macos") {
        47
    } else {
        97
    };
    e.raw_os_error() == Some(unsupported) || e.kind() == std::io::ErrorKind::AddrNotAvailable
}

fn system_has_ipv6() -> bool {
    match std::net::UdpSocket::bind((std::net::Ipv6Addr::UNSPECIFIED, 0)) {
        Ok(_) => true,
        Err(e) => !means_no_ipv6(&e),
    }
}

/// Whether uTP can have this port. Asked in the way of librqbit: on Windows a
/// plain socket does not notice one that is open for IPv4 and IPv6 at once.
pub fn udp_free(rt: &tokio::runtime::Runtime, port: u16, ipv4_only: bool) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let ip: IpAddr = match ipv4_only {
        true => Ipv4Addr::UNSPECIFIED.into(),
        false => Ipv6Addr::UNSPECIFIED.into(),
    };
    let _in_runtime = rt.enter();
    librqbit_dualstack_sockets::UdpSocket::bind_udp((ip, port).into(), Default::default()).is_ok()
}

fn piece_list(fastresume_dir: &Path, infohash: &str) -> PathBuf {
    fastresume_dir.join(format!("{infohash}.bitv"))
}

/// Bring librqbit's saved piece list up to date, in the format it has. Only an
/// existing list, and in place: librqbit made it after the first check and
/// keeps it open. An open torrent only gains pieces, so a write that is cut
/// off or crosses one of librqbit's leaves no piece in it that is not there.
/// Not synced, so that the list cannot reach the disk long before the data.
fn write_pieces(path: &Path, have: impl FnOnce() -> Option<Vec<bool>>) -> std::io::Result<()> {
    use std::io::Write;
    let saved = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        saved => saved?,
    };
    // Looked at after the file, so it is not older.
    let Some(have) = have() else { return Ok(()) };
    let byte = |bits: &[bool]| (0..8).fold(0, |b, i| b << 1 | u8::from(bits.get(i) == Some(&true)));
    let now: Vec<u8> = have.chunks(8).map(byte).collect();
    if now == saved || now.len() != saved.len() {
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(&now)
}

fn is_dht_trouble(e: &anyhow::Error) -> bool {
    let what = e.to_string();
    what.starts_with("error initializing") && what.ends_with("DHT")
}

#[derive(Default)]
struct PreparedTargets {
    /// With their index in the torrent.
    files: Vec<(usize, PathBuf)>,
    dirs: Vec<PathBuf>,
}

fn create_dir_chain(dir: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() || dir.exists() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        create_dir_chain(parent, created)?;
    }
    match std::fs::create_dir(dir) {
        Ok(()) => {
            created.push(dir.to_path_buf());
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Remove only files and directories this add created. Non-empty partial
/// files stay so a later adopt can resume; other processes' files are never
/// touched.
fn rollback_targets(targets: &PreparedTargets) {
    for (_, path) in &targets.files {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.is_file() && meta.len() == 0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    for dir in targets.dirs.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Create missing target files with `create_new`, recording ownership so a
/// failed add can roll back without deleting files another process created.
/// Existing files are left for librqbit to hash-check/adopt. An unticked file is
/// created by librqbit when a piece it shares is written.
fn prepare_targets(
    root: &Path,
    bytes: &[u8],
    only_files: Option<&[usize]>,
) -> Result<PreparedTargets, String> {
    let meta = librqbit::torrent_from_bytes(bytes).map_err(|e| e.to_string())?;
    let validated = meta.info.data.validate().map_err(|e| e.to_string())?;
    check_inside(
        validated
            .iter_file_details()
            .map(|fd| fd.filename.to_pathbuf()),
    )?;
    let mut prepared = PreparedTargets::default();
    for (i, fd) in validated.iter_file_details().enumerate() {
        if fd.attrs().padding || only_files.is_some_and(|only| !only.contains(&i)) {
            continue;
        }
        let relative = fd.filename.to_pathbuf();
        let full = root.join(&relative);
        if let Some(parent) = full.parent() {
            if let Err(e) = create_dir_chain(parent, &mut prepared.dirs) {
                rollback_targets(&prepared);
                return Err(format!("error preparing {full:?}: {e}"));
            }
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&full)
        {
            Ok(_) => prepared.files.push((i, full)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                rollback_targets(&prepared);
                return Err(format!("error preparing {full:?}: {e}"));
            }
        }
    }
    Ok(prepared)
}

impl PeerSession {
    pub fn new(default_output_folder: PathBuf) -> Result<Self, String> {
        Self::new_with_config(default_output_folder, SessionConfig::default())
    }

    /// Session configured from `SessionConfig`: listen port, UPnP/NAT-PMP
    /// port mapping, proxy isolation, and blocklist.
    pub fn new_with_config(
        default_output_folder: PathBuf,
        mut config: SessionConfig,
    ) -> Result<Self, String> {
        // The usual sockets take IPv4 and IPv6 at once, which a system without
        // IPv6 refuses. The saved setting stays as it is.
        if !config.ipv4_only && !system_has_ipv6() {
            log::warn!("this system has no IPv6: using IPv4 only");
            config.ipv4_only = true;
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let strict = config.proxy.strict || config.offline;
        let mut bitv_factory: Option<Arc<dyn librqbit::BitVFactory>> = None;
        if let Some(dir) = config.fastresume_dir.clone() {
            // A store that cannot be created only costs the speedup.
            match rt.block_on(librqbit::DirBitVFactory::new(dir, CONCURRENT_CHECKS)) {
                Ok(f) => bitv_factory = Some(Arc::new(f)),
                Err(e) => log::warn!("fast resume unavailable (continuing without it): {e:#}"),
            }
        }
        let start = |dht: bool, dht_port: Option<u16>| {
            let mut opts = build_options(&config);
            opts.bitv_factory = bitv_factory.clone();
            opts.dht = opts.dht.take().filter(|_| dht);
            if let Some(dht) = &mut opts.dht {
                dht.port = dht_port;
            }
            let stop = opts.cancellation_token.insert(Default::default()).clone();
            let folder = default_output_folder.clone();
            let session = rt.block_on(librqbit::Session::new_with_opts(folder, opts));
            // What it had opened must not stand in the way of the next try.
            session.inspect_err(|_| stop.cancel())
        };
        let utp = config.enable_incoming && config.utp_enabled && !strict;
        let utp_port = Some(config.listen_port).filter(|port| utp && *port != 0);
        // A port that another program holds from the start leaves uTP off too.
        let mut utp_problem = utp_port
            .filter(|port| !udp_free(&rt, *port, config.ipv4_only))
            .map(|port| format!("uTP is off until the next start: UDP port {port} is in use"));
        // The uTP socket of the start before is closed a moment after it is
        // stopped, and librqbit goes on without uTP when the port is taken.
        let mut start_again = |dht: bool, dht_port: Option<u16>| {
            let taken = utp_port.filter(|port| {
                let mut tries = 0..50;
                !tries.any(|_| {
                    let free = udp_free(&rt, *port, config.ipv4_only);
                    if !free {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    free
                })
            });
            utp_problem = taken
                .map(|port| format!("uTP is off until the next start: UDP port {port} is in use"));
            start(dht, dht_port)
        };
        let mut dht_problem = None;
        let mut session = start(true, None);
        if let Some(e) = session.as_ref().err().filter(|e| is_dht_trouble(e)) {
            log::warn!("dht: trying a free port: {e:#}");
            session = start_again(true, Some(0));
        }
        if let Some(e) = session.as_ref().err().filter(|e| is_dht_trouble(e)) {
            dht_problem = Some(format!("DHT is off until the next start: {e:#}"));
            session = start_again(false, None);
        }
        let session = session.map_err(|e| format!("{e:#}"))?;
        let mut backend = Self::wrap(rt, session, default_output_folder);
        backend.dht_problem = dht_problem;
        backend.utp_problem = utp_problem;
        backend.geoip = config.geoip;
        backend.fastresume_dir = config.fastresume_dir;
        backend.set_tracker_add_options(config.disable_trackers, config.tracker_interval_secs);
        if config.natpmp && !strict {
            // Port 0 only reports that there is nothing to map.
            let port = backend.session.announce_port().unwrap_or(0);
            let utp = config.utp_enabled && backend.utp_problem.is_none();
            *guard(&backend.natpmp) = Some(NatPmpHandle::start(port, utp));
        }
        Ok(backend)
    }

    /// Port the session listens on (`None` when the listener is disabled,
    /// e.g. under a strict proxy).
    pub fn listen_port(&self) -> Option<u16> {
        self.session.announce_port()
    }

    /// Port of the DHT; `None` while it is off.
    pub fn dht_port(&self) -> Option<u16> {
        self.session.get_dht().map(|dht| dht.listen_addr().port())
    }

    /// Why this session runs without the DHT that the settings ask for.
    pub fn dht_problem(&self) -> Option<&str> {
        self.dht_problem.as_deref()
    }

    /// Why a start that had to be tried again runs without uTP.
    pub fn utp_problem(&self) -> Option<&str> {
        self.utp_problem.as_deref()
    }

    /// In-order piece fetching (true) or random-start (false), session-wide.
    pub fn set_sequential(&self, sequential: bool) {
        self.session.set_sequential(sequential);
    }

    /// Fetch from HTTP web seeds listed in torrents (BEP 19).
    pub fn set_web_seeds(&self, on: bool) {
        self.session.set_web_seeds_enabled(on);
    }

    /// Super-seeding for peers that connect from now on.
    pub fn set_super_seed(&self, on: bool) {
        self.session.set_super_seed(on);
    }

    /// Peer-wire encryption policy for new connections.
    pub fn set_encryption(&self, mode: crate::automation::EncryptionMode) {
        use crate::automation::EncryptionMode as M;
        use librqbit::mse::EncryptionPolicy as P;
        self.session.set_encryption(match mode {
            M::Disabled => P::Disabled,
            M::Allow => P::Allow,
            M::Prefer => P::Prefer,
            M::Require => P::Require,
        });
    }

    /// Current NAT-PMP state (gateway, external address, mapped port, error).
    pub fn natpmp_status(&self) -> crate::net::NatPmpStatus {
        guard(&self.natpmp)
            .as_ref()
            .map(|h| h.status())
            .unwrap_or_default()
    }

    /// Session honoring the stored settings (listener, DHT, limits, ...).
    pub fn new_with_settings(
        default_output_folder: PathBuf,
        settings: &crate::store::Settings,
    ) -> Result<Self, String> {
        let peer = Self::new_with_config(
            default_output_folder,
            SessionConfig::from_settings(settings),
        )?;
        let (down, up) = crate::commands::effective_caps(settings);
        peer.apply_caps(down, up);
        Ok(peer)
    }

    /// Session without DHT, listeners, or trackers: never fights a running
    /// app instance for ports. Tests only.
    pub fn new_ephemeral(default_output_folder: PathBuf) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let opts = librqbit::SessionOptions {
            dht: None,
            listen: None,
            disable_trackers: true,
            ..Default::default()
        };
        let session = rt
            .block_on(librqbit::Session::new_with_opts(
                default_output_folder.clone(),
                opts,
            ))
            .map_err(|e| e.to_string())?;
        Ok(Self::wrap(rt, session, default_output_folder))
    }

    fn wrap(
        rt: tokio::runtime::Runtime,
        session: Arc<librqbit::Session>,
        default_output: PathBuf,
    ) -> Self {
        Self {
            rt: Arc::new(rt),
            session,
            sources: Arc::new(Mutex::new(HashMap::new())),
            limits: Arc::new(Mutex::new(HashMap::new())),
            pending_dirs: Arc::new(Mutex::new(HashMap::new())),
            pending_specs: Arc::new(Mutex::new(HashMap::new())),
            extra_trackers: Arc::new(Mutex::new(HashMap::new())),
            pending_overwrite: Arc::new(Mutex::new(HashSet::new())),
            resolved: Arc::new(Mutex::new(HashMap::new())),
            trackers: Arc::new(Mutex::new(Vec::new())),
            disable_trackers: Arc::new(Mutex::new(false)),
            tracker_interval: Arc::new(Mutex::new(None)),
            default_output: Arc::new(default_output),
            geoip: None,
            fastresume_dir: None,
            dht_problem: None,
            utp_problem: None,
            differing: Arc::default(),
            marks: Arc::default(),
            natpmp: Arc::new(Mutex::new(None)),
            gate: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Share the VPN gate (`true` = open). Set it before cloning the session.
    pub fn set_network_gate(&mut self, gate: Arc<AtomicBool>) {
        self.gate = gate;
    }

    /// Extra trackers merged into every added torrent (refreshed daily from
    /// the trackerslist URL). Applies to new adds and restarts; live
    /// torrents keep the list they started with.
    pub fn set_trackers(&self, list: Vec<String>) {
        *guard(&self.trackers) = list;
    }

    pub fn remember_source(&self, infohash: &str, source: Source) {
        guard(&self.sources).insert(infohash.to_owned(), source);
    }
    fn block<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future,
    {
        debug_assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "PeerSession must not block on a Tokio runtime thread"
        );
        self.rt.block_on(fut)
    }

    fn add_with_source(
        &self,
        infohash: &str,
        source: &Source,
        overwrite: bool,
        guarded: Option<(&Path, GuardedStorageFactory)>,
    ) -> Result<Option<Arc<librqbit::ManagedTorrent>>, EngineError> {
        let backend_err = |e: anyhow::Error| match e.downcast_ref::<Refused>() {
            Some(refused) => EngineError::Refused(refused.0.clone()),
            None => EngineError::Backend(format!("add {infohash}: {e:#}")),
        };
        let limit = guard(&self.limits)
            .get(infohash)
            .copied()
            .map(|l| l as usize);
        let spec = guard(&self.pending_specs).remove(infohash);
        let (output_folder, only_files, file_priorities, sequential) = match spec {
            Some(spec) => {
                let base = if spec.output_dir.trim().is_empty() {
                    self.default_output.as_path().to_path_buf()
                } else {
                    PathBuf::from(spec.output_dir)
                };
                // Empty means `Original` single-file: content lands directly
                // under the base dir. Multi-file `Original` jobs always carry
                // a real folder (the engine resolves it at add/admit time),
                // so this arm never sees them. "." (`NoSubfolder`) joins to
                // the same base; the torrent structure beneath is preserved.
                let output_folder = if spec.folder.is_empty() {
                    base.to_string_lossy().into_owned()
                } else {
                    base.join(&spec.folder).to_string_lossy().into_owned()
                };
                (
                    Some(output_folder),
                    spec.only_files,
                    spec.file_priorities,
                    spec.sequential,
                )
            }
            None => (guard(&self.pending_dirs).remove(infohash), None, None, None),
        };
        // A magnet is only added once its metadata is known: librqbit's
        // add_torrent waits for metadata without a timeout, and that wait
        // must never happen while the engine lock is held.
        // Imports reuse the files qBittorrent already downloaded: an
        // earlier `set_import_overwrite` upgrades this add to overwrite.
        let overwrite = overwrite || guard(&self.pending_overwrite).remove(infohash);
        let root = output_folder
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| (*self.default_output).clone());
        let torrent_bytes = match source {
            Source::Magnet { .. } => match guard(&self.resolved).get(infohash).cloned() {
                Some(bytes) => bytes,
                None => return Err(EngineError::NotReady(infohash.to_owned())),
            },
            Source::TorrentBytes { bytes } => bytes.clone(),
        };
        // A private torrent must only use its own trackers. A magnet is here
        // with its metadata, so this covers it too.
        let trackers = if torrent_is_private(&torrent_bytes) {
            Vec::new()
        } else {
            let mut all = guard(&self.trackers).clone();
            all.extend(self.added_trackers(infohash));
            all
        };
        // A guarded open creates its own files, after comparing every path.
        let prepared = match &guarded {
            Some(_) => PreparedTargets::default(),
            None => prepare_targets(&root, &torrent_bytes, only_files.as_deref())
                .map_err(|e| EngineError::Backend(format!("add {infohash}: {e}")))?,
        };
        let marks = self.marks_for(infohash, &root);
        marks.created(&prepared.files);
        let is_guarded = guarded.is_some();
        let (output_folder, root, inner) = match guarded {
            Some((root, factory)) => (
                Some(root.to_string_lossy().into_owned()),
                root.to_path_buf(),
                factory.with_marks(marks.clone()).boxed(),
            ),
            None => {
                let own = OwnFilesFactory {
                    root: root.clone(),
                    only: only_files.clone(),
                    marks: marks.clone(),
                };
                // Named also when it is the default folder: librqbit must mean
                // the place the files were prepared in.
                let folder = root.to_string_lossy().into_owned();
                (Some(folder), root, own.boxed())
            }
        };
        let storage_factory = MarkedStorageFactory { inner, root, marks };
        let web_seeds = crate::create::read_url_list(&torrent_bytes);
        let add = librqbit::AddTorrent::from_bytes(bytes::Bytes::from(torrent_bytes));
        let opts = librqbit::AddTorrentOptions {
            // Nothing may run before the engine has saved where it is.
            paused: is_guarded,
            sequential,
            peer_limit: limit,
            overwrite,
            output_folder,
            only_files,
            file_priorities,
            force_tracker_interval: *guard(&self.tracker_interval),
            disable_trackers: *guard(&self.disable_trackers),
            trackers: if trackers.is_empty() {
                None
            } else {
                Some(trackers)
            },
            storage_factory: Some(storage_factory.boxed()),
            ..Default::default()
        };
        // The timeout future is built inside `block` so it runs on the runtime.
        let fut = async {
            tokio::time::timeout(
                Duration::from_secs(60),
                self.session.add_torrent(add, Some(opts)),
            )
            .await
        };
        let resp = match self.block(fut) {
            Err(_) => {
                rollback_targets(&prepared);
                return Err(EngineError::Backend(format!("add {infohash}: timed out")));
            }
            Ok(Err(e)) => {
                rollback_targets(&prepared);
                return Err(backend_err(e));
            }
            Ok(Ok(res)) => res,
        };
        // An already managed torrent uses other storage than the one asked for.
        if is_guarded && !matches!(resp, librqbit::AddTorrentResponse::Added(..)) {
            return Err(EngineError::Refused(format!(
                "{infohash} is already open; try again"
            )));
        }
        match resp.into_handle() {
            Some(handle) => {
                if !web_seeds.is_empty() {
                    self.session.set_web_seeds(handle.info_hash(), web_seeds);
                }
                Ok(Some(handle))
            }
            None => {
                rollback_targets(&prepared);
                Err(EngineError::Backend(format!(
                    "session returned no handle for {infohash}"
                )))
            }
        }
    }
}

impl PeerSession {
    fn added_trackers(&self, infohash: &str) -> Vec<String> {
        let all = guard(&self.extra_trackers);
        all.get(infohash).cloned().unwrap_or_default()
    }

    /// The job id of an open torrent: see [`names_torrent`].
    fn job_key(&self, handle: &librqbit::ManagedTorrent) -> String {
        let id = handle.info_hash().as_string();
        let sources = guard(&self.sources);
        if sources.contains_key(&id) {
            return id;
        }
        handle
            .info_hash_v2()
            .map(|v2| v2.truncate_for_dht().as_string())
            .filter(|v2| sources.contains_key(v2))
            .unwrap_or(id)
    }

    /// The hash librqbit knows a job's torrent by: the reverse of `job_key`.
    fn own_hash(&self, infohash: &str) -> String {
        let bytes = match guard(&self.sources).get(infohash) {
            Some(Source::TorrentBytes { bytes }) => Some(bytes.clone()),
            _ => None,
        };
        bytes
            .or_else(|| guard(&self.resolved).get(infohash).cloned())
            .and_then(|bytes| {
                let meta = librqbit::torrent_from_bytes(&bytes).ok()?;
                Some(meta.info_hash.as_string())
            })
            .unwrap_or_else(|| infohash.to_owned())
    }

    /// The metadata of an open v2 or hybrid torrent as it is now.
    fn live_v2_bytes(&self, infohash: &str) -> Option<Vec<u8>> {
        let id = librqbit::api::TorrentIdOrHash::parse(infohash).ok()?;
        let handle = self.session.get(id)?;
        handle.info_hash_v2()?;
        handle.with_metadata(|md| md.torrent_bytes.to_vec()).ok()
    }

    /// The marks of a torrent whose files are in `root`; those it has for
    /// another folder say nothing there.
    fn marks_for(&self, infohash: &str, root: &Path) -> Arc<LiveMarks> {
        let mut all = guard(&self.marks);
        let known = all
            .get(infohash)
            .filter(|marks| marks.is_for(root))
            .cloned();
        let marks = known.unwrap_or_else(|| Arc::new(LiveMarks::new(root.to_path_buf())));
        all.insert(infohash.to_owned(), marks.clone());
        marks
    }

    /// A failed or timed-out add must not leave something in the session that
    /// blocks every retry; another owner's entry stays. Names what is left.
    fn open_guarded(
        &mut self,
        infohash: &str,
        root: &Path,
        guarded: GuardedStorageFactory,
    ) -> Result<<Self as Backend>::Handle, EngineError> {
        let Some(source) = guard(&self.sources).get(infohash).cloned() else {
            return Err(EngineError::Backend(format!(
                "no remembered source for {infohash}"
            )));
        };
        let added = self.add_with_source(infohash, &source, true, Some((root, guarded.clone())));
        guard(&self.differing).insert(infohash.to_owned(), guarded.differing());
        added.map_err(|e| self.undo_guarded(infohash, &guarded, e))
    }

    fn undo_guarded(
        &self,
        infohash: &str,
        guarded: &GuardedStorageFactory,
        error: EngineError,
    ) -> EngineError {
        if guarded.opened() {
            let id = librqbit::api::TorrentIdOrHash::parse(infohash);
            if let Err(e) = id.and_then(|id| self.block(self.session.delete(id, false))) {
                log::error!("guarded add of {infohash}: cannot remove the leftover: {e:#}");
            }
        }
        let left = guarded.created();
        if left.is_empty() {
            return error;
        }
        let left: Vec<String> = left.iter().map(|p| p.display().to_string()).collect();
        EngineError::Refused(format!(
            "{error}; left in place, empty: {}",
            left.join(", ")
        ))
    }
}

impl crate::engine::RememberSource for PeerSession {
    fn remember_torrent_bytes(&self, infohash: &str, bytes: Vec<u8>) {
        self.remember_source(infohash, Source::TorrentBytes { bytes });
    }
}

impl Backend for PeerSession {
    type Handle = Option<Arc<librqbit::ManagedTorrent>>;

    fn set_extra_trackers(&mut self, infohash: &str, trackers: &[String]) {
        let mut all = guard(&self.extra_trackers);
        if trackers.is_empty() {
            all.remove(infohash);
        } else {
            all.insert(infohash.to_owned(), trackers.to_vec());
        }
    }

    fn known_trackers(&self, infohash: &str) -> Vec<String> {
        let mut known = match guard(&self.sources).get(infohash) {
            Some(Source::Magnet { link }) => magnet_trackers(link),
            Some(Source::TorrentBytes { bytes }) => torrent_trackers(bytes),
            None => Vec::new(),
        };
        if let Some(bytes) = guard(&self.resolved).get(infohash) {
            known.extend(torrent_trackers(bytes));
        }
        known.extend(guard(&self.trackers).iter().cloned());
        known
    }

    fn configure_add(&mut self, infohash: &str, spec: &AddSpec) {
        guard(&self.pending_specs).insert(infohash.to_owned(), spec.clone());
    }

    fn set_import_overwrite(&mut self, infohash: &str, overwrite: bool) {
        let mut pending = guard(&self.pending_overwrite);
        if overwrite {
            pending.insert(infohash.to_owned());
        } else {
            pending.remove(infohash);
        }
    }

    fn set_tracker_add_options(&self, disable: bool, interval_secs: u64) {
        *guard(&self.disable_trackers) = disable;
        *guard(&self.tracker_interval) =
            (interval_secs != 0).then(|| Duration::from_secs(interval_secs));
    }

    /// Global speed caps in KiB/s; 0 means unlimited. Applies immediately
    /// to in-flight torrents, not just new adds.
    fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        use std::num::NonZeroU32;
        self.session
            .ratelimits
            .set_download_bps(NonZeroU32::new(down_kbps.saturating_mul(1024)));
        self.session
            .ratelimits
            .set_upload_bps(NonZeroU32::new(up_kbps.saturating_mul(1024)));
    }

    fn add_torrent(&mut self, infohash: &str) -> Result<Self::Handle, EngineError> {
        let Some(source) = guard(&self.sources).get(infohash).cloned() else {
            return Err(EngineError::Backend(format!(
                "no remembered source for {infohash}"
            )));
        };
        // Existing files are hash-checked and matching pieces adopted.
        self.add_with_source(infohash, &source, true, None)
    }

    fn restore_torrent(
        &mut self,
        infohash: &str,
        resume: &[u8],
    ) -> Result<Self::Handle, EngineError> {
        match decode_source(resume) {
            Ok(source) => {
                guard(&self.sources).insert(infohash.to_owned(), source.clone());
                // Restored jobs continue their own partial files.
                self.add_with_source(infohash, &source, true, None)
            }
            Err(_) => Err(EngineError::BadResume(infohash.to_owned())),
        }
    }

    fn remember_restored(&mut self, infohash: &str, source: &[u8], metadata: Option<&[u8]>) {
        if let Ok(source) = decode_source(source) {
            self.remember_source(infohash, source);
        }
        if let Some(bytes) = metadata {
            guard(&self.resolved).insert(infohash.to_owned(), bytes.to_vec());
        }
    }

    fn add_guarded(
        &mut self,
        infohash: &str,
        root: &Path,
        root_id: FileId,
        plan: Vec<Expect>,
    ) -> Result<Self::Handle, EngineError> {
        // A have-list saved for the old place must not be trusted here.
        let stale = self
            .fastresume_dir
            .as_ref()
            .map(|dir| piece_list(dir, &self.own_hash(infohash)));
        let guarded = GuardedStorageFactory::new(root.to_path_buf(), root_id, plan, stale);
        self.open_guarded(infohash, root, guarded)
    }

    fn reopen_guarded(
        &mut self,
        infohash: &str,
        root: &Path,
        root_id: FileId,
        plan: Vec<Expect>,
    ) -> Result<Self::Handle, EngineError> {
        let guarded = GuardedStorageFactory::new(root.to_path_buf(), root_id, plan, None);
        self.open_guarded(infohash, root, guarded)
    }

    fn marks_files(&self) -> bool {
        true
    }

    fn file_marks(&self, infohash: &str) -> Option<FileMarks> {
        guard(&self.marks).get(infohash)?.to_save()
    }

    fn set_file_marks(&mut self, infohash: &str, marks: Option<FileMarks>) {
        let mut all = guard(&self.marks);
        match marks {
            Some(marks) => all.insert(infohash.to_owned(), LiveMarks::from_saved(marks).into()),
            None => all.remove(infohash),
        };
    }

    fn differing(&self, infohash: &str) -> Vec<(usize, u64)> {
        let seen = guard(&self.differing).get(infohash).cloned();
        seen.map_or(Vec::new(), |seen| guard(&seen).iter().copied().collect())
    }

    fn pause_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError> {
        // Pausing a paused torrent is an error to librqbit, but one that is
        // live in spite of the flag still has to be stopped.
        if let Some(h) = handle
            .as_ref()
            .filter(|h| !h.is_paused() || h.live().is_some())
        {
            self.block(self.session.pause(h))
                .map_err(|e| EngineError::Backend(format!("pause: {e:#}")))?;
        }
        self.save_pieces(handle);
        Ok(())
    }

    /// librqbit does this only every 16 MB and when the torrent is finished.
    fn save_pieces(&self, handle: &Self::Handle) {
        let (Some(h), Some(dir)) = (handle, &self.fastresume_dir) else {
            return;
        };
        let path = piece_list(dir, &h.info_hash().as_string());
        if let Err(e) = write_pieces(&path, || Some(h.have_pieces_snapshot().ok()?.0)) {
            log::warn!("cannot save the finished pieces in {}: {e}", path.display());
        }
    }

    fn resume_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError> {
        if let Some(h) = handle.as_ref().filter(|h| h.live().is_none()) {
            if let Some(seen) = guard(&self.differing).get(&self.job_key(h)) {
                guard(seen).clear();
            }
            self.block(self.session.unpause(h))
                .map_err(|e| EngineError::Backend(format!("resume: {e:#}")))?;
        }
        Ok(())
    }

    fn remove_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError> {
        if let Some(h) = handle {
            let id = librqbit::api::TorrentIdOrHash::Hash(h.info_hash());
            self.block(self.session.delete(id, false))
                .map_err(|e| EngineError::Backend(format!("remove: {e:#}")))?;
            guard(&self.differing).remove(&self.job_key(h));
        }
        Ok(())
    }

    fn set_peer_limit(&mut self, handle: &Self::Handle, limit: u32) {
        if let Some(h) = handle {
            guard(&self.limits).insert(self.job_key(h), limit);
            h.set_peer_limit(limit as usize);
        }
    }

    fn set_torrent_limits(&mut self, handle: &Self::Handle, down_kbps: u32, up_kbps: u32) -> bool {
        use std::num::NonZeroU32;
        let Some(live) = handle.as_ref().and_then(|h| h.live()) else {
            return false;
        };
        let limits = live.ratelimits();
        limits.set_download_bps(NonZeroU32::new(down_kbps.saturating_mul(1024)));
        limits.set_upload_bps(NonZeroU32::new(up_kbps.saturating_mul(1024)));
        true
    }

    fn set_output_dir(&mut self, infohash: &str, dir: String) {
        guard(&self.pending_dirs).insert(infohash.to_owned(), dir);
    }

    fn stats(&self, handle: &Self::Handle) -> EngineStats {
        self.snapshot(handle).stats
    }

    fn snapshot(&self, handle: &Self::Handle) -> Snapshot {
        let Some(h) = handle else {
            return Snapshot::default();
        };
        let s = h.stats();
        let checking = matches!(s.state, librqbit::TorrentStatsState::Initializing { .. });
        let (down_speed, up_speed, peers, seeds, peers_seen, wasted_bytes, fetched_bytes) =
            match s.live {
                Some(live) => (
                    live.download_speed.as_bytes(),
                    live.upload_speed.as_bytes(),
                    live.snapshot.peer_stats.live,
                    live.snapshot.peer_stats.live_seeders,
                    live.snapshot.peer_stats.seen,
                    // Fetched minus hash-checked: discarded bytes (upper bound,
                    // includes in-flight chunks).
                    live.snapshot
                        .fetched_bytes
                        .saturating_sub(live.snapshot.downloaded_and_checked_bytes),
                    live.snapshot.fetched_bytes,
                ),
                None => (0, 0, 0, 0, 0, 0, 0),
            };
        let stats = EngineStats {
            size_bytes: s.total_bytes,
            downloaded_bytes: s.progress_bytes,
            fetched_bytes,
            down_speed,
            up_speed,
            peers,
            seeds,
            peers_seen,
            wasted_bytes,
        };
        Snapshot {
            stats,
            checking,
            progress: s.file_progress,
        }
    }

    fn resume_data(&self, handle: &Self::Handle) -> Vec<u8> {
        match handle {
            Some(h) => {
                let id = self.job_key(h);
                guard(&self.sources)
                    .get(&id)
                    .map(encode_source)
                    .unwrap_or_else(|| b"null".to_vec())
            }
            None => b"null".to_vec(),
        }
    }

    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        guard(&self.sources).get(infohash).map(encode_source)
    }

    fn resolved_torrent_bytes(&self, infohash: &str) -> Option<Vec<u8>> {
        // A v2 magnet's piece layers are learned from peers after its
        // metadata: the open torrent has them, and they are kept here.
        if let Some(bytes) = self.live_v2_bytes(infohash) {
            guard(&self.resolved).insert(infohash.to_owned(), bytes.clone());
            return Some(bytes);
        }
        guard(&self.resolved).get(infohash).cloned()
    }

    fn file_list(&self, handle: &Self::Handle) -> Option<Vec<ListedFile>> {
        let handle = handle.as_ref()?;
        handle
            .with_metadata(|md| {
                md.info
                    .iter_file_details()
                    .enumerate()
                    .map(|(index, fd)| ListedFile {
                        index,
                        path: fd.filename.to_pathbuf().to_string_lossy().into_owned(),
                        len: fd.len,
                    })
                    .collect()
            })
            .ok()
    }

    fn current_only(&self, handle: &Self::Handle) -> Option<Vec<usize>> {
        handle.as_ref().and_then(|h| h.only_files())
    }

    fn set_only_files(&mut self, handle: &Self::Handle, only: &HashSet<usize>) {
        if let Some(handle) = handle.as_ref() {
            let mut want: Vec<usize> = only.iter().copied().collect();
            want.sort_unstable();
            // Already applied at add time: nothing left to change.
            let current = handle.only_files().map(|mut cur| {
                cur.sort_unstable();
                cur
            });
            if current.as_deref() == Some(want.as_slice()) {
                return;
            }
            if let Err(e) = self.block(self.session.update_only_files(handle, only)) {
                log::error!("update_only_files failed for {} files: {e:#}", only.len());
            }
        }
    }

    fn tracker_rows(
        &self,
        _handle: &Self::Handle,
        infohash: &str,
    ) -> Vec<crate::engine::TrackerRow> {
        let source = guard(&self.sources).get(infohash).cloned();
        let resolved = match &source {
            Some(Source::TorrentBytes { .. }) => None,
            _ => guard(&self.resolved).get(infohash).cloned(),
        };
        let private = match &source {
            Some(Source::TorrentBytes { bytes }) => torrent_is_private(bytes),
            _ => resolved.as_deref().is_some_and(torrent_is_private),
        };
        let source_urls = match &source {
            Some(Source::Magnet { link }) => magnet_trackers(link),
            Some(Source::TorrentBytes { bytes }) => torrent_trackers(bytes),
            None => resolved.map(|b| torrent_trackers(&b)).unwrap_or_default(),
        };
        let mut extras = if private {
            Vec::new()
        } else {
            guard(&self.trackers).clone()
        };
        let added = if private {
            Vec::new()
        } else {
            self.added_trackers(infohash)
        };
        extras.extend(added.iter().cloned());
        if source_urls.is_empty() && extras.is_empty() {
            return Vec::new();
        }
        // librqbit exposes no announce state or per-tracker stats yet, so
        // report Unknown instead of guessing Working/Stopped.
        let status = "Unknown".to_owned();
        merge_tracker_urls(source_urls, extras)
            .into_iter()
            .map(|(url, tier)| crate::engine::TrackerRow {
                protocol: tracker_protocol(&url),
                message: if added.contains(&url) {
                    "Added by you".to_owned()
                } else if tier == 0 {
                    "Configured tracker".to_owned()
                } else {
                    "Extra tracker list".to_owned()
                },
                url,
                tier,
                status: status.clone(),
                peers: None,
                seeds: None,
                leeches: None,
                downloaded: None,
                next_announce: None,
            })
            .collect()
    }

    fn peer_rows(&self, handle: &Self::Handle) -> Vec<crate::engine::PeerRow> {
        let Some(h) = handle.as_ref() else {
            return Vec::new();
        };
        let Some(live) = h.live() else {
            return Vec::new();
        };
        let snap = live.per_peer_stats_snapshot(Default::default());
        let mut rows: Vec<crate::engine::PeerRow> = snap
            .peers
            .into_iter()
            .map(|(addr, stats)| {
                // `stream_connect::ConnectionKind` is private to librqbit, so
                // map its Display text ("tcp"/"uTP"/"socks") instead.
                let connection = match stats.conn_kind.map(|kind| kind.to_string()).as_deref() {
                    Some("tcp") => "BT",
                    Some(s) if s.eq_ignore_ascii_case("utp") => "µTP",
                    Some(s) if s.eq_ignore_ascii_case("socks") => "SOCKS",
                    _ => "—",
                }
                .to_owned();
                let country = crate::geoip::parse_peer_ip(&addr)
                    .and_then(|ip| crate::geoip::country_for(self.geoip.as_deref(), ip))
                    .unwrap_or_else(|| "-".to_owned());
                crate::engine::PeerRow {
                    port: peer_port(&addr),
                    flags: peer_flags(
                        stats.counters.uploaded_bytes,
                        stats.counters.fetched_bytes,
                        stats.counters.incoming_connections,
                    ),
                    connection,
                    country,
                    addr,
                    client: stats.client_name.unwrap_or_else(|| "unknown".to_owned()),
                    downloaded_bytes: stats.counters.fetched_bytes,
                    uploaded_bytes: stats.counters.uploaded_bytes,
                }
            })
            .collect();
        rows.sort_by(|a, b| a.addr.cmp(&b.addr));
        rows
    }

    fn file_progress(&self, handle: &Self::Handle) -> Vec<u64> {
        self.snapshot(handle).progress
    }

    fn have_pieces(&self, handle: &Self::Handle) -> Option<crate::engine::PieceBitfield> {
        let h = handle.as_ref()?;
        let (mut have, piece_length) = h.have_pieces_snapshot().ok()?;
        // The bitfield is padded to whole bytes.
        let pieces = h.with_metadata(|md| md.lengths().total_pieces()).ok()?;
        have.truncate(pieces as usize);
        Some(crate::engine::PieceBitfield { have, piece_length })
    }

    fn torrent_meta(&self, handle: &Self::Handle) -> Option<crate::engine::TorrentMeta> {
        let h = handle.as_ref()?;
        let id = self.job_key(h);
        let bytes = guard(&self.sources)
            .get(&id)
            .and_then(|s| match s {
                Source::TorrentBytes { bytes } => Some(bytes.clone()),
                Source::Magnet { .. } => None,
            })
            .or_else(|| guard(&self.resolved).get(&id).cloned())?;
        let meta = librqbit::torrent_from_bytes(&bytes).ok()?;
        fn utf8(b: &[u8]) -> Option<&str> {
            std::str::from_utf8(b).ok()
        }
        Some(crate::engine::TorrentMeta {
            comment: meta
                .comment
                .as_ref()
                .and_then(|b| utf8(b.as_ref()))
                .map(str::to_owned),
            created_by: meta
                .created_by
                .as_ref()
                .and_then(|b| utf8(b.as_ref()))
                .map(str::to_owned),
            creation_date: meta.creation_date.map(|d| d as u64),
        })
    }

    fn speed_caps_kbps(&self) -> (u32, u32) {
        let down = self
            .session
            .ratelimits
            .get_download_bps()
            .map(|n| n.get() / 1024)
            .unwrap_or(0);
        let up = self
            .session
            .ratelimits
            .get_upload_bps()
            .map(|n| n.get() / 1024)
            .unwrap_or(0);
        (down, up)
    }

    fn session_uploaded(&self, handle: &Self::Handle) -> u64 {
        handle
            .as_ref()
            .map(|h| h.stats().uploaded_bytes)
            .unwrap_or(0)
    }

    fn is_checking(&self, handle: &Self::Handle) -> bool {
        self.snapshot(handle).checking
    }

    fn current_priorities(&self, handle: &Self::Handle) -> Option<Vec<usize>> {
        handle.as_ref().and_then(|h| h.file_priorities())
    }

    fn set_file_priorities(&mut self, handle: &Self::Handle, order: &[usize]) {
        if let Some(handle) = handle.as_ref() {
            // Already applied at add time: nothing left to change.
            if handle.file_priorities().as_deref() == Some(order) {
                return;
            }
            if let Err(e) = self.block(self.session.update_file_priorities(handle, order)) {
                log::error!(
                    "update_file_priorities failed for {} files: {e:#}",
                    order.len()
                );
            }
        }
    }

    fn resolve_files(&self, link: &str) -> Result<Vec<ListedFile>, EngineError> {
        // A session without a VPN has nothing to keep a direct peer inside it.
        if !self.gate.load(Ordering::SeqCst) {
            return Err(EngineError::NetworkDown);
        }
        let asked = crate::commands::parse_magnet(link)
            .map_err(|e| EngineError::Backend(format!("resolve magnet: {e}")))?;
        let opts = librqbit::AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        let add = librqbit::AddTorrent::from_url(link.to_owned());
        let fut = async {
            tokio::time::timeout(
                Duration::from_secs(20),
                self.session.add_torrent(add, Some(opts)),
            )
            .await
        };
        let resp = match self.block(fut) {
            Err(_) => {
                return Err(EngineError::Backend("resolve magnet: timed out".to_owned()));
            }
            Ok(res) => res.map_err(|e| EngineError::Backend(format!("resolve magnet: {e:#}")))?,
        };
        match resp {
            librqbit::AddTorrentResponse::ListOnly(list) => {
                // Also under the id the link's job has, which differs for a
                // hybrid torrent named by its `btmh` hash alone.
                let asked = crate::commands::magnet_id(&asked);
                let mut resolved = guard(&self.resolved);
                if let Some(asked) = asked {
                    resolved.insert(asked, list.torrent_bytes.to_vec());
                }
                resolved.insert(list.info_hash.as_string(), list.torrent_bytes.to_vec());
                drop(resolved);
                Ok(list
                    .info
                    .iter_file_details()
                    .enumerate()
                    .map(|(index, fd)| ListedFile {
                        index,
                        path: fd.filename.to_pathbuf().to_string_lossy().into_owned(),
                        len: fd.len,
                    })
                    .collect())
            }
            _ => Err(EngineError::Backend(
                "expected list-only response".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod partial_add_tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pixeltorrent-partial-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rollback_removes_only_files_this_add_created() {
        let root = temp("cleanup");
        let owned = root.join("Show").join("owned.bin");
        std::fs::create_dir_all(root.join("Show")).unwrap();
        let prepared = PreparedTargets {
            files: vec![(0, owned.clone())],
            dirs: Vec::new(),
        };
        std::fs::write(&owned, b"").unwrap();
        std::fs::write(root.join("Show").join("other.bin"), b"").unwrap();
        std::fs::write(root.join("Show").join("keep.bin"), b"data").unwrap();
        rollback_targets(&prepared);
        assert!(!owned.exists());
        assert!(root.join("Show").join("other.bin").exists());
        assert_eq!(
            std::fs::read(root.join("Show").join("keep.bin")).unwrap(),
            b"data"
        );
    }

    #[test]
    fn rollback_keeps_nonempty_owned_data_and_removes_only_new_dirs() {
        let root = temp("dirs");
        let dir = root.join("NewDir").join("Sub");
        let file = dir.join("partial.bin");
        let mut dirs = Vec::new();
        create_dir_chain(&dir, &mut dirs).unwrap();
        std::fs::write(&file, b"partial").unwrap();
        let prepared = PreparedTargets {
            files: vec![(0, file.clone())],
            dirs,
        };
        rollback_targets(&prepared);
        assert!(file.exists());
        assert!(root.join("NewDir").exists());
        std::fs::write(root.join("unrelated"), b"x").unwrap();
        let dir2 = root.join("Another").join("Sub");
        let mut dirs2 = Vec::new();
        create_dir_chain(&dir2, &mut dirs2).unwrap();
        let prepared2 = PreparedTargets {
            files: vec![(0, dir2.join("empty.bin"))],
            dirs: dirs2,
        };
        std::fs::write(dir2.join("empty.bin"), b"").unwrap();
        rollback_targets(&prepared2);
        assert!(!dir2.exists());
        assert!(root.join("unrelated").exists());
    }

    #[test]
    fn prepare_targets_rolls_back_only_created_paths() {
        let root = temp("prepare");
        let existing = root.join("existing.bin");
        std::fs::write(&existing, b"abc").unwrap();
        let mut torrent = b"d8:announce0:4:infod5:filesld6:lengthi20e4:pathl5:a.txteed6:lengthi30e4:pathl5:b.txteee4:name4:Show12:piece lengthi16384e6:pieces20:".to_vec();
        torrent.extend_from_slice(&[0u8; 20]);
        torrent.extend_from_slice(b"ee");
        let prepared = prepare_targets(&root, &torrent, None).unwrap();
        assert!(root.join("a.txt").exists());
        assert!(root.join("b.txt").exists());
        let made = vec![(0, root.join("a.txt")), (1, root.join("b.txt"))];
        assert_eq!(prepared.files, made);
        std::fs::write(root.join("other-empty.bin"), b"").unwrap();
        std::fs::write(root.join("a.txt"), b"partial").unwrap();
        rollback_targets(&prepared);
        assert!(root.join("a.txt").exists());
        assert!(!root.join("b.txt").exists());
        assert!(root.join("other-empty.bin").exists());
        assert_eq!(std::fs::read(&existing).unwrap(), b"abc");
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;

    /// On Windows a name with a drive letter is a path of its own.
    #[test]
    fn a_file_name_cannot_lead_out_of_the_folder() {
        let root = std::env::temp_dir().join(format!("pt-inside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let drive = std::env::temp_dir().to_string_lossy()[..2].to_owned();
        let drive = if cfg!(windows) {
            drive
        } else {
            "C:".to_owned()
        };
        let name = format!("{drive}pt-outside-{}", std::process::id());
        let mut bytes = format!(
            "d4:infod5:filesld6:lengthi1e4:pathl5:a.txteed6:lengthi1e4:pathl3:sub{}:{name}eee\
             4:name1:x12:piece lengthi16384e6:pieces20:",
            name.len()
        )
        .into_bytes();
        bytes.extend([b'a'; 20]);
        bytes.extend(b"ee");
        // Not among the chosen files, but it could be ticked later.
        for only in [None, Some(&[0][..])] {
            let prepared = prepare_targets(&root, &bytes, only);
            if cfg!(windows) {
                assert!(prepared.is_err_and(|e| e.contains("leads out")));
                assert!(list_files_from_bytes(&bytes).is_err());
                assert!(!Path::new(&name).exists() && !root.exists());
            } else {
                let made = prepared.unwrap().files;
                assert!(made.iter().all(|(_, path)| path.starts_with(&root)));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(check_inside([PathBuf::from("a/../../b")].into_iter()).is_err());
        assert!(check_inside([PathBuf::from("/b")].into_iter()).is_err());
        assert!(check_inside([PathBuf::from("a/b")].into_iter()).is_ok());
    }
}

#[cfg(test)]
mod guarded_add_tests {
    use super::*;

    #[test]
    fn a_failed_guarded_add_takes_out_its_own_entry_and_names_the_empty_files() {
        let base = std::env::temp_dir().join(format!("pt-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // A have-list that is a folder cannot be dropped.
        let stale = base.join("stale");
        std::fs::create_dir_all(&stale).unwrap();
        let mut bytes =
            b"d4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:".to_vec();
        bytes.extend([0u8; 20]);
        bytes.extend(b"ee");
        let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
        let hash = meta.info_hash.as_string();
        let id = librqbit::api::TorrentIdOrHash::parse(&hash).unwrap();
        let source = Source::TorrentBytes { bytes };
        let session = PeerSession::new_ephemeral(base.clone()).unwrap();
        // The error is injected when the add itself works.
        let fail = |stale: Option<PathBuf>| {
            let plan = vec![Expect::Absent];
            let guarded = GuardedStorageFactory::new(base.clone(), None, plan, stale);
            let place = Some((base.as_path(), guarded.clone()));
            let added = session.add_with_source(&hash, &source, true, place);
            let error = added.err();
            let error = error.unwrap_or(EngineError::Backend("injected".to_owned()));
            let said = session.undo_guarded(&hash, &guarded, error).to_string();
            let _ = std::fs::remove_file(base.join("x.txt"));
            said
        };

        let said = fail(Some(stale));
        assert!(said.contains("old piece list"), "{said}");
        assert!(said.contains("x.txt"), "{said}");
        let said = fail(None);
        assert!(said.contains("injected"), "{said}");
        assert!(said.contains("x.txt"), "{said}");
        assert!(session.session.get(id).is_none());

        // Not this attempt's: it stays.
        session.add_with_source(&hash, &source, true, None).unwrap();
        let said = fail(None);
        assert!(said.contains("already open"), "{said}");
        assert!(session.session.get(id).is_some());
    }
}

#[cfg(test)]
mod vpn_option_tests {
    use super::*;

    #[test]
    fn bind_device_reaches_the_session_options() {
        let config = SessionConfig {
            bind_device: Some("wg0".to_owned()),
            ..Default::default()
        };
        let opts = build_options(&config);
        assert_eq!(opts.bind_device_name.as_deref(), Some("wg0"));
        assert!(opts.dht.is_some());
        assert!(opts.listen.is_some());
        assert_eq!(
            build_options(&SessionConfig::default()).bind_device_name,
            None
        );
    }

    #[test]
    fn offline_turns_every_network_feature_off() {
        let opts = build_options(&SessionConfig {
            offline: true,
            ..Default::default()
        });
        assert!(opts.dht.is_none());
        assert!(opts.disable_trackers);
        assert!(opts.disable_local_service_discovery);
        assert!(opts.listen.is_none());
    }

    #[test]
    fn from_settings_leaves_the_binding_to_the_caller() {
        let settings = crate::store::Settings {
            vpn_only: true,
            vpn_adapter: "wg0".to_owned(),
            ..Default::default()
        };
        let config = SessionConfig::from_settings(&settings);
        assert_eq!(config.bind_device, None);
        assert!(!config.offline);
    }

    #[test]
    fn only_a_missing_ipv6_counts_as_no_ipv6() {
        use std::io::{Error, ErrorKind};
        let unsupported = match std::env::consts::OS {
            "windows" => 10047,
            "macos" => 47,
            _ => 97,
        };
        assert!(means_no_ipv6(&Error::from_raw_os_error(unsupported)));
        assert!(means_no_ipv6(&ErrorKind::AddrNotAvailable.into()));
        assert!(!means_no_ipv6(&ErrorKind::PermissionDenied.into()));
        assert!(!means_no_ipv6(&ErrorKind::AddrInUse.into()));
    }

    /// Where there is no IPv6 (as in some containers) this is the real case.
    #[test]
    fn a_session_starts_with_the_default_addresses() {
        let dir = std::env::temp_dir().join(format!("pt-default-ip-{}", std::process::id()));
        let started = PeerSession::new_with_config(
            dir.clone(),
            SessionConfig {
                dht_enabled: false,
                lsd_enabled: false,
                ..Default::default()
            },
        );
        assert!(started.is_ok(), "{:?}", started.err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
