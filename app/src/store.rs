use crate::series::{QualityProfile, Series};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static CORRUPT_SEEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

/// True only the first time a corrupt path is seen in this process, so a
/// per-tick reload of the same broken file does not flood the log.
fn log_corrupt_once(path: &Path) -> bool {
    CORRUPT_SEEN
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.to_path_buf())
}

fn clear_corrupt_log(path: &Path) {
    CORRUPT_SEEN
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(path);
}

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Json(serde_json::Error),
    Corrupt { path: PathBuf },
    IdCollision { id: String },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "store io error: {e}"),
            StoreError::Json(e) => write!(f, "store json error: {e}"),
            StoreError::Corrupt { path } => write!(f, "corrupt file: {}", path.display()),
            StoreError::IdCollision { id } => write!(f, "feed id collision: {id}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(e) => Some(e),
            StoreError::Json(e) => Some(e),
            StoreError::Corrupt { .. } => None,
            StoreError::IdCollision { .. } => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError::Json(e)
    }
}

fn default_true() -> bool {
    true
}

/// Persisted view preferences for the torrent table and sidebar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default = "default_true")]
    pub compact_view: bool,
    #[serde(default = "default_status_filter")]
    pub status_filter: String,
    #[serde(default = "default_sort_by")]
    pub sort_by: String,
    #[serde(default)]
    pub sort_desc: bool,
    #[serde(default = "default_true")]
    pub show_status: bool,
    #[serde(default)]
    pub show_size: bool,
    #[serde(default = "default_true")]
    pub show_progress: bool,
    #[serde(default = "default_true")]
    pub show_down: bool,
    #[serde(default = "default_true")]
    pub show_up: bool,
    #[serde(default)]
    pub show_peers: bool,
    #[serde(default = "default_true")]
    pub show_eta: bool,
    #[serde(default = "default_true")]
    pub show_ratio: bool,
    #[serde(default = "default_true")]
    pub show_added: bool,
    /// Per-column pixel widths keyed by column name; absent keys use defaults.
    #[serde(default)]
    pub col_widths: BTreeMap<String, i32>,
    /// Left-to-right order of compact torrent columns, including Name.
    #[serde(default)]
    pub col_order: Vec<String>,
    /// Default for the add dialog: put files in a folder named after the
    /// torrent (true) or directly in the chosen save path (false).
    /// Superseded by `content_layout`; kept so old settings stay loadable.
    #[serde(default = "default_true")]
    pub save_in_folder: bool,
    /// Preferred layout, written by the settings page and the add dialog.
    /// `None` (old files) migrates from `save_in_folder`: false becomes
    /// `NoSubfolder`, anything else `Subfolder`.
    #[serde(default)]
    pub content_layout: Option<ContentLayout>,
    /// Dark window colours; false is the light theme.
    #[serde(default)]
    pub dark_theme: bool,
}

impl UiPrefs {
    /// Effective layout: the stored choice, or the legacy bool for old files.
    pub fn layout(&self) -> ContentLayout {
        self.content_layout.unwrap_or(if self.save_in_folder {
            ContentLayout::Subfolder
        } else {
            ContentLayout::NoSubfolder
        })
    }

    /// Keep the legacy bool in sync so old readers still see the default.
    pub fn set_layout(&mut self, layout: ContentLayout) {
        self.content_layout = Some(layout);
        self.save_in_folder = matches!(layout, ContentLayout::Subfolder);
    }
}

/// Where a torrent's content lands, qBittorrent-style. `Original` keeps
/// the torrent's own structure (multi-file keeps its root folder,
/// single-file lands directly); `Subfolder` always wraps content in a
/// folder named after the torrent; `NoSubfolder` puts content directly in
/// the save dir (exact for single-file; multi-file keeps its internal
/// root because librqbit preserves structure under the output folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ContentLayout {
    #[serde(rename = "original")]
    Original,
    #[serde(rename = "subfolder")]
    #[default]
    // Matches the long-standing behavior (always a torrent folder).
    Subfolder,
    #[serde(rename = "no_subfolder")]
    NoSubfolder,
}

impl ContentLayout {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_lowercase().as_str() {
            "original" => Self::Original,
            "no_subfolder" | "no-subfolder" | "flat" | "none" => Self::NoSubfolder,
            _ => Self::Subfolder,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Subfolder => "subfolder",
            Self::NoSubfolder => "no_subfolder",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Subfolder => "Create subfolder",
            Self::NoSubfolder => "Don't create subfolder",
        }
    }
}

fn default_status_filter() -> String {
    "all".to_owned()
}

fn default_sort_by() -> String {
    "queue".to_owned()
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            compact_view: true,
            status_filter: default_status_filter(),
            sort_by: default_sort_by(),
            sort_desc: false,
            show_status: true,
            show_size: false,
            show_progress: true,
            show_down: true,
            show_up: true,
            show_peers: false,
            show_eta: true,
            show_ratio: true,
            show_added: true,
            col_widths: BTreeMap::new(),
            col_order: Vec::new(),
            save_in_folder: true,
            content_layout: None,
            dark_theme: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub ui: UiPrefs,
    pub per_torrent_cap: u32,
    pub total_cap: u32,
    pub max_active: u32,
    pub save_path: String,
    pub poll_secs: u64,
    #[serde(default)]
    pub last_used_dir: String,
    #[serde(default = "default_tracker_list_url")]
    pub tracker_list_url: String,
    #[serde(default)]
    pub trackers_updated_at: u64,
    #[serde(default)]
    pub down_cap_kbps: u32,
    #[serde(default)]
    pub up_cap_kbps: u32,
    // Seed-to-ratio goal; 0 disables. Applied in the worker tick.
    #[serde(default)]
    pub share_ratio: f32,
    // Alternative ("reduced") speed preset; 0 means unlimited.
    #[serde(default)]
    pub alt_down_cap_kbps: u32,
    #[serde(default)]
    pub alt_up_cap_kbps: u32,
    // True when the reduced preset is the live one.
    #[serde(default)]
    pub speed_reduced: bool,
    // Incoming connections. A fixed port (0 = random) needs a restart.
    #[serde(default = "default_true")]
    pub enable_incoming: bool,
    #[serde(default)]
    pub listen_port: u16,
    /// UPnP port forwarding. Still loads files written as `upnp_enabled`.
    #[serde(default, alias = "upnp_enabled")]
    pub upnp: bool,
    #[serde(default)]
    pub ipv4_only: bool,
    #[serde(default)]
    pub utp_enabled: bool,
    // Peer discovery. DHT/LSD need a restart; disabling trackers and the
    // force interval apply to newly added torrents.
    #[serde(default = "default_true")]
    pub dht_enabled: bool,
    #[serde(default = "default_true")]
    pub lsd_enabled: bool,
    #[serde(default)]
    pub disable_trackers: bool,
    // Forced tracker re-announce interval; 0 means the librqbit default.
    #[serde(default)]
    pub tracker_interval_secs: u64,
    // Blocklist URL for the session; needs a restart.
    #[serde(default)]
    pub blocklist_url: String,
    // Seeding time goal in minutes; 0 disables. `seed_remove` picks the
    // action when a goal is met: pause (false) or remove (true, no delete).
    #[serde(default)]
    pub seed_time_mins: u64,
    #[serde(default)]
    pub seed_remove: bool,
    // New adds start paused when true.
    #[serde(default)]
    pub start_paused: bool,
    // Tracker list refresh backoff: consecutive failures and the next time a
    // fetch may be attempted.
    #[serde(default)]
    pub trackers_failures: u32,
    #[serde(default)]
    pub trackers_retry_at: u64,
    // One-time migration of per-feed rule fields into standalone rules.
    // Set once the feeds have been converted and their legacy fields
    // cleared, so reopening the Downloader never resurrects them.
    #[serde(default)]
    pub rules_migrated: bool,
    // NAT-PMP mapping, proxy isolation, blocklist files and GeoIP are all
    // opt-in; the session picks them up on restart.
    #[serde(default)]
    pub natpmp_enabled: bool,
    /// SOCKS5 or HTTP proxy URL; empty disables proxying.
    #[serde(default)]
    pub proxy_url: String,
    /// Route all traffic through the proxy (fail-closed isolation). Requires
    /// a socks5:// or socks5h:// proxy; ignored when `proxy_url` is empty.
    #[serde(default = "default_true")]
    pub proxy_all: bool,
    #[serde(default)]
    pub blocklist_enabled: bool,
    /// Local blocklist file (PeerGuardian, eMule DAT, plain IP/CIDR).
    #[serde(default)]
    pub blocklist_path: String,
    #[serde(default)]
    pub geoip_enabled: bool,
    /// Path to a MaxMind DB (.mmdb) country database.
    #[serde(default)]
    pub geoip_db_path: String,
    /// Notifications, tray, disk guard, suspicious-file warning, update check.
    #[serde(default)]
    pub quiet: crate::quiet::QuietPrefs,
}

fn default_tracker_list_url() -> String {
    crate::trackers::DEFAULT_TRACKER_LIST_URL.to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ui: UiPrefs::default(),
            per_torrent_cap: 50,
            total_cap: 200,
            max_active: 5,
            save_path: String::new(),
            poll_secs: 300,
            last_used_dir: String::new(),
            tracker_list_url: default_tracker_list_url(),
            trackers_updated_at: 0,
            down_cap_kbps: 0,
            up_cap_kbps: 0,
            share_ratio: 0.0,
            alt_down_cap_kbps: 0,
            alt_up_cap_kbps: 0,
            speed_reduced: false,
            enable_incoming: true,
            listen_port: 0,
            upnp: false,
            ipv4_only: false,
            utp_enabled: false,
            dht_enabled: true,
            lsd_enabled: true,
            disable_trackers: false,
            tracker_interval_secs: 0,
            blocklist_url: String::new(),
            seed_time_mins: 0,
            seed_remove: false,
            start_paused: false,
            trackers_failures: 0,
            trackers_retry_at: 0,
            rules_migrated: false,
            natpmp_enabled: false,
            proxy_url: String::new(),
            proxy_all: true,
            blocklist_enabled: false,
            blocklist_path: String::new(),
            geoip_enabled: false,
            geoip_db_path: String::new(),
            quiet: crate::quiet::QuietPrefs::default(),
        }
    }
}

/// Items kept per feed so a show followed later can still be backfilled
/// from items the live feed has already dropped.
pub const ENTRY_CACHE_CAP: usize = 3000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CachedEntry {
    pub title: String,
    pub link: String,
    pub time: u64,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub id: String,
    pub url: String,
    /// Optional display name for the feeds list. Empty means derive from
    /// the filter or the feed host.
    #[serde(default)]
    pub name: String,
    pub filter: String,
    #[serde(default)]
    pub episodes: String,
    #[serde(default)]
    pub must: String,
    #[serde(default)]
    pub must_not: String,
    #[serde(default)]
    pub rule_dir: String,
    #[serde(default)]
    pub min_quality: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub video_codec: String,
    #[serde(default)]
    pub audio_codec: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub group: String,
    /// Quality for shows followed from this feed: empty (best), "1080p" or "720p".
    #[serde(default)]
    pub follow_quality: String,
    /// Give every followed show its own folder.
    #[serde(default)]
    pub show_folders: bool,
    pub last_seen: Option<u64>,
    pub seen: Vec<String>,
}

impl Feed {
    pub fn new(url: &str, filter: &str) -> Self {
        Self {
            id: feed_id(url),
            url: url.to_owned(),
            name: String::new(),
            filter: filter.to_owned(),
            episodes: String::new(),
            must: String::new(),
            must_not: String::new(),
            rule_dir: String::new(),
            min_quality: String::new(),
            source: String::new(),
            video_codec: String::new(),
            audio_codec: String::new(),
            version: String::new(),
            group: String::new(),
            follow_quality: String::new(),
            show_folders: true,
            last_seen: None,
            seen: Vec::new(),
        }
    }
}

fn check_infohash(infohash: &str) -> Result<(), StoreError> {
    if !infohash.is_empty() && infohash.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(StoreError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bad infohash: {infohash}"),
        )))
    }
}

fn feed_id(url: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Handle to the on-disk data files. Clones refer to the same files, so open
/// one store and clone it for every owner instead of opening it twice.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    resumes: PathBuf,
}

impl Store {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let resumes = dir.join("resumes");
        fs::create_dir_all(&resumes)?;
        Ok(Self { dir, resumes })
    }

    fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    fn feeds_path(&self) -> PathBuf {
        self.dir.join("rss.json")
    }

    fn resume_path(&self, infohash: &str) -> PathBuf {
        self.resumes.join(format!("{infohash}.json"))
    }

    fn backup_path(path: &Path) -> PathBuf {
        let name = format!(
            "{}.bak",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        path.with_file_name(name)
    }

    /// Write `bytes` to `path` via a synced temp file and rename, so a power
    /// cut leaves either the old file or the complete new one.
    fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        use std::io::Write;
        let tmp = path.with_extension("tmp");
        {
            let mut file = fs::File::create(&tmp).map_err(|e| {
                log::error!(
                    "store: cannot create temp file {} for {}: {e}",
                    tmp.display(),
                    path.display()
                );
                StoreError::Io(e)
            })?;
            file.write_all(bytes).map_err(|e| {
                log::error!("store: cannot write temp file {}: {e}", tmp.display());
                StoreError::Io(e)
            })?;
            file.sync_all().map_err(|e| {
                log::error!("store: cannot sync temp file {}: {e}", tmp.display());
                StoreError::Io(e)
            })?;
        }
        fs::rename(&tmp, path).map_err(|e| {
            log::error!(
                "store: cannot replace {} with {}: {e}",
                path.display(),
                tmp.display()
            );
            StoreError::Io(e)
        })?;
        Ok(())
    }

    fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        if path.exists() {
            let bak = Self::backup_path(path);
            fs::copy(path, &bak).map_err(|e| {
                log::error!(
                    "store: cannot back up {} to {}: {e}",
                    path.display(),
                    bak.display()
                );
                StoreError::Io(e)
            })?;
        }
        Self::write_synced(path, bytes)
    }

    fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => {
                log::error!("store: cannot read {}: {e}", path.display());
                Err(StoreError::Io(e))
            }
        }
    }

    /// Load JSON from `path`. A missing file yields `missing`; a corrupt main
    /// file falls back to `<path>.bak` and heals the main file. The bool is true
    /// when the value came from the backup. Every failure logs its detail.
    fn load_json_backup<T: DeserializeOwned>(
        path: &Path,
        missing: T,
    ) -> Result<(T, bool), StoreError> {
        let Some(bytes) = Self::read_optional(path)? else {
            return Ok((missing, false));
        };
        let main_err = match serde_json::from_slice::<T>(&bytes) {
            Ok(value) => {
                clear_corrupt_log(path);
                return Ok((value, false));
            }
            Err(e) => e,
        };
        let report = log_corrupt_once(path);
        let bak = Self::backup_path(path);
        if report {
            log::warn!(
                "store: {} is corrupt ({main_err}); trying backup {}",
                path.display(),
                bak.display()
            );
        }
        match Self::read_optional(&bak) {
            Ok(Some(bak_bytes)) => match serde_json::from_slice::<T>(&bak_bytes) {
                Ok(value) => {
                    if let Err(e) = Self::write_synced(path, &bak_bytes) {
                        if report {
                            log::warn!(
                                "store: loaded {} from backup but could not heal main file: {e}",
                                path.display()
                            );
                        }
                    } else {
                        log::warn!("store: restored {} from backup", path.display());
                        clear_corrupt_log(path);
                    }
                    Ok((value, true))
                }
                Err(e) => {
                    if report {
                        log::error!("store: backup {} is also corrupt: {e}", bak.display());
                    }
                    Err(StoreError::Corrupt {
                        path: path.to_path_buf(),
                    })
                }
            },
            Ok(None) => {
                if report {
                    log::error!(
                        "store: backup {} is missing; cannot recover {}",
                        bak.display(),
                        path.display()
                    );
                }
                Err(StoreError::Corrupt {
                    path: path.to_path_buf(),
                })
            }
            Err(e) => {
                log::error!("store: cannot read backup {}: {e}", bak.display());
                Err(e)
            }
        }
    }

    /// Parse a JSON file, falling back to its `.bak` and healing the main file.
    /// `None` when the main file is missing; `Corrupt` when neither copy parses.
    fn read_json_with_backup<T: serde::de::DeserializeOwned>(
        path: &Path,
    ) -> Result<Option<T>, StoreError> {
        let Some(bytes) = Self::read_optional(path)? else {
            return Ok(None);
        };
        if let Ok(value) = serde_json::from_slice(&bytes) {
            return Ok(Some(value));
        }
        let bak = Self::backup_path(path);
        if let Some(bak_bytes) = Self::read_optional(&bak)? {
            if let Ok(value) = serde_json::from_slice(&bak_bytes) {
                let _ = Self::write_synced(path, &bak_bytes);
                return Ok(Some(value));
            }
        }
        Err(StoreError::Corrupt {
            path: path.to_path_buf(),
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), StoreError> {
        if !settings.save_path.is_empty() {
            fs::create_dir_all(&settings.save_path)?;
        }
        let bytes = serde_json::to_vec_pretty(settings)?;
        Self::write_atomic(&self.settings_path(), &bytes)
    }

    /// Load settings, falling back to `settings.json.bak` when the main file
    /// is corrupt. The second value carries a notice for the user when the
    /// backup was used. Only `Corrupt` is returned when both copies fail.
    pub fn load_settings_recover(&self) -> Result<(Settings, Option<String>), StoreError> {
        let (settings, restored) =
            Self::load_json_backup(&self.settings_path(), Settings::default())?;
        let notice = restored.then(|| "settings.json was corrupt; restored from backup".to_owned());
        let mut settings = settings;
        settings.quiet.apply_opt_in();
        Ok((settings, notice))
    }

    pub fn load_settings(&self) -> Result<Settings, StoreError> {
        self.load_settings_recover().map(|(settings, _)| settings)
    }

    fn load_feed_map(&self) -> Result<BTreeMap<String, Feed>, StoreError> {
        Ok(Self::load_json_backup(&self.feeds_path(), BTreeMap::new())?.0)
    }

    pub fn load_feeds(&self) -> Result<Vec<Feed>, StoreError> {
        Ok(self.load_feed_map()?.into_values().collect())
    }

    pub fn add_feed(&self, feed: &Feed) -> Result<(), StoreError> {
        let mut map = self.load_feed_map()?;
        if let Some(existing) = map.get(&feed.id) {
            if existing.url != feed.url {
                return Err(StoreError::IdCollision {
                    id: feed.id.clone(),
                });
            }
        }
        map.insert(feed.id.clone(), feed.clone());
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.feeds_path(), &bytes)
    }

    /// Replace the whole feed list atomically (backs up the old file).
    pub fn save_feeds(&self, feeds: &[Feed]) -> Result<(), StoreError> {
        let map: BTreeMap<&str, &Feed> = feeds.iter().map(|f| (f.id.as_str(), f)).collect();
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.feeds_path(), &bytes)
    }

    pub fn remove_feed(&self, id: &str) -> Result<bool, StoreError> {
        let mut map = self.load_feed_map()?;
        if map.remove(id).is_none() {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.feeds_path(), &bytes)?;
        Ok(true)
    }

    fn rules_path(&self) -> PathBuf {
        self.dir.join("rules.json")
    }

    fn load_rule_map(&self) -> Result<BTreeMap<String, crate::rules::DownloadRule>, StoreError> {
        Ok(Self::load_json_backup(&self.rules_path(), BTreeMap::new())?.0)
    }

    /// Download rules, sorted by id. Missing file means none yet; a corrupt
    /// main file falls back to `rules.json.bak` like every other store file.
    pub fn load_rules(&self) -> Result<Vec<crate::rules::DownloadRule>, StoreError> {
        Ok(self.load_rule_map()?.into_values().collect())
    }

    pub fn save_rules(&self, rules: &[crate::rules::DownloadRule]) -> Result<(), StoreError> {
        let map: BTreeMap<&str, &crate::rules::DownloadRule> =
            rules.iter().map(|r| (r.id.as_str(), r)).collect();
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.rules_path(), &bytes)
    }

    pub fn upsert_rule(&self, rule: &crate::rules::DownloadRule) -> Result<(), StoreError> {
        let mut map = self.load_rule_map()?;
        map.insert(rule.id.clone(), rule.clone());
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.rules_path(), &bytes)
    }

    pub fn remove_rule(&self, id: &str) -> Result<bool, StoreError> {
        let mut map = self.load_rule_map()?;
        if map.remove(id).is_none() {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.rules_path(), &bytes)?;
        Ok(true)
    }

    fn read_path(&self) -> PathBuf {
        self.dir.join("read.json")
    }

    fn load_read_map(&self) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
        Ok(Self::load_json_backup(&self.read_path(), BTreeMap::new())?.0)
    }

    /// Read item keys per feed. Missing file means nothing read yet.
    pub fn load_read(&self) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
        self.load_read_map()
    }

    /// Mark item keys as read for a feed. Unknown feeds are still recorded
    /// so a removed-then-readded feed does not resurrect unread dots.
    pub fn mark_items_read(&self, feed_id: &str, keys: &[String]) -> Result<(), StoreError> {
        let mut map = self.load_read_map()?;
        let list = map.entry(feed_id.to_owned()).or_default();
        for key in keys {
            if !list.iter().any(|k| k == key) {
                list.push(key.clone());
            }
        }
        if list.len() > 500 {
            list.drain(..list.len() - 500);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.read_path(), &bytes)
    }

    fn queue_path(&self) -> PathBuf {
        self.dir.join("queue.json")
    }

    /// Manual queue order (job ids, top first). Lives in its own `queue.json`
    /// so saving the order never rewrites settings.json. Older installs kept
    /// `queue_order` inside settings.json; that value is read once when
    /// queue.json is absent.
    pub fn load_queue(&self) -> Result<Vec<String>, StoreError> {
        match Self::read_json_with_backup(&self.queue_path())? {
            Some(order) => Ok(order),
            None => self.load_legacy_queue(),
        }
    }

    fn load_legacy_queue(&self) -> Result<Vec<String>, StoreError> {
        #[derive(Deserialize)]
        struct LegacyQueue {
            #[serde(default)]
            queue_order: Vec<String>,
        }
        let settings_path = self.settings_path();
        let Some(bytes) = Self::read_optional(&settings_path)? else {
            return Ok(Vec::new());
        };
        match serde_json::from_slice::<LegacyQueue>(&bytes) {
            Ok(legacy) => return Ok(legacy.queue_order),
            Err(e) => {
                log::warn!(
                    "store: legacy queue in {} is unreadable: {e}",
                    settings_path.display()
                );
            }
        }
        let bak = Self::backup_path(&settings_path);
        match Self::read_optional(&bak)? {
            Some(bak_bytes) => match serde_json::from_slice::<LegacyQueue>(&bak_bytes) {
                Ok(legacy) => Ok(legacy.queue_order),
                Err(e) => {
                    log::warn!(
                        "store: legacy queue backup {} is unreadable: {e}",
                        bak.display()
                    );
                    Ok(Vec::new())
                }
            },
            None => Ok(Vec::new()),
        }
    }

    pub fn save_queue(&self, order: &[String]) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(order)?;
        Self::write_atomic(&self.queue_path(), &bytes)
    }

    fn cache_path(&self) -> PathBuf {
        self.dir.join("search_cache.json")
    }

    fn load_cache_map(&self) -> Result<BTreeMap<String, Vec<CachedEntry>>, StoreError> {
        Ok(Self::read_json_with_backup(&self.cache_path())?.unwrap_or_default())
    }

    /// Merge entries into a feed's search cache keyed by entry key, capping
    /// at `ENTRY_CACHE_CAP` per feed and evicting the oldest by time.
    pub fn save_entry_cache(
        &self,
        feed_id: &str,
        entries: &[CachedEntry],
    ) -> Result<(), StoreError> {
        let mut map = self.load_cache_map()?;
        let list = map.entry(feed_id.to_owned()).or_default();
        for e in entries {
            if let Some(slot) = list.iter_mut().find(|old| old.key == e.key) {
                if e.time >= slot.time {
                    *slot = e.clone();
                }
            } else {
                list.push(e.clone());
            }
        }
        if list.len() > ENTRY_CACHE_CAP {
            list.sort_by_key(|e| e.time);
            list.drain(..list.len() - ENTRY_CACHE_CAP);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.cache_path(), &bytes)
    }

    pub fn load_entry_cache(&self, feed_id: &str) -> Result<Vec<CachedEntry>, StoreError> {
        Ok(self.load_cache_map()?.remove(feed_id).unwrap_or_default())
    }

    pub fn load_all_entry_caches(&self) -> Result<Vec<(String, Vec<CachedEntry>)>, StoreError> {
        Ok(self.load_cache_map()?.into_iter().collect())
    }

    pub fn save_resume(&self, infohash: &str, data: &[u8]) -> Result<(), StoreError> {
        check_infohash(infohash)?;
        let path = self.resume_path(infohash);
        let bak = self.resumes.join(format!("{infohash}.bak"));
        if path.exists() {
            fs::copy(&path, &bak).map_err(|e| {
                log::error!(
                    "store: cannot back up resume {} to {}: {e}",
                    path.display(),
                    bak.display()
                );
                StoreError::Io(e)
            })?;
        }
        Self::write_synced(&path, data)
    }

    /// Load a resume. When the main file is corrupt (for example an empty
    /// file left by an interrupted write), fall back to `resumes/<id>.bak`
    /// and heal the main file. `Corrupt` only when neither copy parses.
    pub fn load_resume(&self, infohash: &str) -> Result<Vec<u8>, StoreError> {
        check_infohash(infohash)?;
        let path = self.resume_path(infohash);
        let Some(bytes) = Self::read_optional(&path)? else {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no resume for {infohash}"),
            )));
        };
        if let Err(main_err) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            let report = log_corrupt_once(&path);
            let bak = self.resumes.join(format!("{infohash}.bak"));
            if report {
                log::warn!(
                    "store: resume {} is corrupt ({main_err}); trying backup {}",
                    path.display(),
                    bak.display()
                );
            }
            match Self::read_optional(&bak) {
                Ok(Some(bak_bytes)) => {
                    match serde_json::from_slice::<serde_json::Value>(&bak_bytes) {
                        Ok(_) => {
                            if let Err(e) = Self::write_synced(&path, &bak_bytes) {
                                if report {
                                    log::warn!(
                                        "store: loaded resume {infohash} from backup but could not heal main file: {e}"
                                    );
                                }
                            } else {
                                log::warn!("store: restored resume {infohash} from backup");
                                clear_corrupt_log(&path);
                            }
                            return Ok(bak_bytes);
                        }
                        Err(e) => {
                            if report {
                                log::error!(
                                    "store: resume backup {} is also corrupt: {e}",
                                    bak.display()
                                );
                            }
                        }
                    }
                }
                Ok(None) => {
                    if report {
                        log::error!(
                            "store: resume backup {} is missing; cannot recover {infohash}",
                            bak.display()
                        );
                    }
                }
                Err(e) => {
                    log::error!("store: cannot read resume backup {}: {e}", bak.display());
                    return Err(e);
                }
            }
            return Err(StoreError::Corrupt { path });
        }
        clear_corrupt_log(&path);
        Ok(bytes)
    }

    pub fn remove_resume(&self, infohash: &str) -> Result<(), StoreError> {
        check_infohash(infohash)?;
        let path = self.resume_path(infohash);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => {
                log::error!("store: cannot remove resume {}: {e}", path.display());
                Err(StoreError::Io(e))
            }
        }
    }

    pub fn list_resumes(&self) -> Result<Vec<String>, StoreError> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.resumes)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                ids.push(stem.to_owned());
            }
        }
        ids.sort();
        Ok(ids)
    }

    fn series_path(&self) -> PathBuf {
        self.dir.join("series.json")
    }

    fn load_series_map(&self) -> Result<BTreeMap<String, Series>, StoreError> {
        Ok(Self::load_json_backup(&self.series_path(), BTreeMap::new())?.0)
    }

    /// All series, sorted by id. Missing file means none yet.
    pub fn load_series(&self) -> Result<Vec<Series>, StoreError> {
        Ok(self.load_series_map()?.into_values().collect())
    }

    /// Replace the whole series list atomically (backs up the old file).
    pub fn save_series(&self, series: &[Series]) -> Result<(), StoreError> {
        let map: BTreeMap<&str, &Series> = series.iter().map(|s| (s.id.as_str(), s)).collect();
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.series_path(), &bytes)
    }

    pub fn upsert_series(&self, series: &Series) -> Result<(), StoreError> {
        let mut map = self.load_series_map()?;
        map.insert(series.id.clone(), series.clone());
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.series_path(), &bytes)
    }

    pub fn remove_series(&self, id: &str) -> Result<bool, StoreError> {
        let mut map = self.load_series_map()?;
        if map.remove(id).is_none() {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.series_path(), &bytes)?;
        Ok(true)
    }

    fn decisions_path(&self) -> PathBuf {
        self.dir.join("decisions.json")
    }

    /// Latest automatic decision per feed item. Missing means none yet; a
    /// corrupt file falls back to its `.bak`.
    pub fn load_decisions(&self) -> Result<crate::decisions::Decisions, StoreError> {
        Ok(Self::load_json_backup(
            &self.decisions_path(),
            crate::decisions::Decisions::default(),
        )?
        .0)
    }

    pub fn save_decisions(
        &self,
        decisions: &crate::decisions::Decisions,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(decisions)?;
        Self::write_atomic(&self.decisions_path(), &bytes)
    }

    fn tags_path(&self) -> PathBuf {
        self.dir.join("tags.json")
    }

    /// User-defined tag names and per-job assignments. Missing file means
    /// none yet; a corrupt main file falls back to `tags.json.bak`.
    fn picks_path(&self) -> PathBuf {
        self.dir.join("picks.json")
    }

    /// Remembered show choices for items the parser could not place.
    pub fn load_picks(&self) -> Result<crate::following::Picks, StoreError> {
        Ok(Self::read_json_with_backup(&self.picks_path())?.unwrap_or_default())
    }

    pub fn save_picks(&self, picks: &crate::following::Picks) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(picks)?;
        Self::write_atomic(&self.picks_path(), &bytes)
    }

    fn relocation_journal_path(&self) -> PathBuf {
        self.dir.join("relocation-journal.json")
    }

    pub fn load_relocation_journal(
        &self,
    ) -> Result<Option<crate::relocation::RelocationJournal>, StoreError> {
        match Self::read_json_with_backup(&self.relocation_journal_path()) {
            Ok(Some(j)) => Ok(Some(j)),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save_relocation_journal(
        &self,
        journal: &crate::relocation::RelocationJournal,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(journal)?;
        Self::write_atomic(&self.relocation_journal_path(), &bytes)
    }

    pub fn clear_relocation_journal(&self) -> Result<(), StoreError> {
        let path = self.relocation_journal_path();
        let bak = Self::backup_path(&path);
        for file in [path, bak] {
            match fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(StoreError::Io(e)),
            }
        }
        Ok(())
    }

    pub fn load_tags(&self) -> Result<crate::tags::Tags, StoreError> {
        Ok(Self::load_json_backup(&self.tags_path(), crate::tags::Tags::default())?.0)
    }

    pub fn save_tags(&self, tags: &crate::tags::Tags) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(tags)?;
        Self::write_atomic(&self.tags_path(), &bytes)
    }

    fn stats_path(&self) -> PathBuf {
        self.dir.join("stats.json")
    }

    /// Lifetime totals; empty when none were saved. A corrupt main file falls
    /// back to `stats.json.bak`.
    pub fn load_stats(&self) -> Result<crate::stats::LifetimeStats, StoreError> {
        Ok(Self::load_json_backup(&self.stats_path(), crate::stats::LifetimeStats::default())?.0)
    }

    pub fn save_stats(&self, stats: &crate::stats::LifetimeStats) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(stats)?;
        Self::write_atomic(&self.stats_path(), &bytes)
    }

    fn automation_path(&self) -> PathBuf {
        self.dir.join("automation.json")
    }

    /// Automation and transfer-behaviour settings; defaults when none were
    /// saved. A corrupt main file falls back to `automation.json.bak`.
    pub fn load_automation(&self) -> Result<crate::automation::Automation, StoreError> {
        Ok(Self::load_json_backup(
            &self.automation_path(),
            crate::automation::Automation::default(),
        )?
        .0)
    }

    pub fn save_automation(&self, auto: &crate::automation::Automation) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(auto)?;
        Self::write_atomic(&self.automation_path(), &bytes)
    }

    fn trackers_path(&self) -> PathBuf {
        self.dir.join("trackers.txt")
    }

    pub fn save_trackers(&self, raw: &[u8]) -> Result<(), StoreError> {
        Self::write_atomic(&self.trackers_path(), raw)
    }

    pub fn load_trackers(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Self::read_optional(&self.trackers_path())
    }
}

pub fn series_id_for(title: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in title.trim().to_lowercase().bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// One [`Series`] per distinct feed title (case-insensitive). Feeds sharing
/// a title merge into one series with combined `feed_urls` instead of
/// suffixed duplicates that would each match the same releases. Skips legacy
/// feeds with an empty filter. Ids stay deterministic from the title.
pub fn migrate_feeds_to_series(feeds: &[Feed]) -> Vec<Series> {
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut out: Vec<Series> = Vec::new();
    for feed in feeds {
        let title = feed.filter.trim();
        if title.is_empty() {
            continue;
        }
        if let Some(&at) = index.get(&title.to_lowercase()) {
            let url = feed.url.trim();
            if !url.is_empty() && !out[at].feed_urls.iter().any(|u| u == url) {
                out[at].feed_urls.push(url.to_owned());
            }
            continue;
        }
        index.insert(title.to_lowercase(), out.len());
        let mut series = Series::new(&series_id_for(title), title);
        if !feed.url.trim().is_empty() {
            series.feed_urls = vec![feed.url.clone()];
        }
        series.folder = feed.rule_dir.clone();
        series.profile = QualityProfile {
            min_quality: feed.min_quality.clone(),
            source: feed.source.clone(),
            video_codec: feed.video_codec.clone(),
            audio_codec: feed.audio_codec.clone(),
            version: feed.version.clone(),
            required_group: feed.group.clone(),
            ..Default::default()
        };
        out.push(series);
    }
    out
}
