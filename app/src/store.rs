use crate::sealed;
use crate::series::{QualityProfile, Series};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
    /// Named filters listed in the sidebar.
    #[serde(default)]
    pub saved_filters: Vec<crate::presets::SavedFilter>,
    /// Name of the saved filter that is switched on; empty for none.
    #[serde(default)]
    pub active_filter: String,
    /// Named column layouts.
    #[serde(default)]
    pub column_presets: Vec<crate::presets::ColumnPreset>,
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
    /// Follow the desktop's light or dark setting; `dark_theme` then holds
    /// what it last said.
    #[serde(default)]
    pub follow_system_theme: bool,
    /// Accent colour key (`appearance::ACCENTS`); empty is pink.
    #[serde(default)]
    pub accent: String,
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
            saved_filters: Vec::new(),
            active_filter: String::new(),
            column_presets: Vec::new(),
            save_in_folder: true,
            content_layout: None,
            dark_theme: false,
            follow_system_theme: false,
            accent: String::new(),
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
    /// Unix time when a temporary Reduced mode ends; 0 when there is none.
    /// Read it through `temporary_until`.
    #[serde(default)]
    pub reduced_until: u64,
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
    /// Kill switch: only download while a VPN adapter is connected. Peer,
    /// tracker and DHT traffic is bound to that adapter.
    #[serde(default)]
    pub vpn_only: bool,
    /// Adapter name to bind to; empty means auto-detect a VPN adapter.
    #[serde(default)]
    pub vpn_adapter: String,
    /// With `vpn_only`, also hold feed checks and the app's other downloads
    /// to the VPN.
    #[serde(default = "default_true")]
    pub vpn_pause_feeds: bool,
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
    /// Files that new torrents leave out.
    #[serde(default)]
    pub file_skip: crate::file_presets::FileSkip,
    /// What to do on a metered network: "", "pause" or "reduce".
    #[serde(default)]
    pub metered_action: String,
}

/// A temporary Reduced mode ends within a day; the extra hour is for a clock
/// change. A later end means that the system clock was set back.
const LONGEST_TEMPORARY_SECS: u64 = 25 * 3600;

impl Settings {
    /// When the temporary Reduced mode running at `now` ends.
    pub fn temporary_until(&self, now: u64) -> Option<u64> {
        let left = self.reduced_until.saturating_sub(now);
        (1..=LONGEST_TEMPORARY_SECS)
            .contains(&left)
            .then_some(self.reduced_until)
    }

    /// The Reduced limits apply, switched on for good or for a while.
    pub fn is_reduced(&self) -> bool {
        self.speed_reduced || self.temporary_until(crate::rss::now_unix()).is_some()
    }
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
            reduced_until: 0,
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
            vpn_only: false,
            vpn_adapter: String::new(),
            vpn_pause_feeds: true,
            blocklist_enabled: false,
            blocklist_path: String::new(),
            geoip_enabled: false,
            geoip_db_path: String::new(),
            quiet: crate::quiet::QuietPrefs::default(),
            file_skip: Default::default(),
            metered_action: String::new(),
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

/// The JSON files in `dir`, the one changed last first.
fn newest_first(dir: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<_> = files
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .map(|path| (fs::metadata(&path).and_then(|m| m.modified()).ok(), path))
        .collect();
    files.sort();
    files.into_iter().rev().map(|(_, path)| path).collect()
}

fn feed_id(url: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// The bytes of a settings file and what they parse to.
type ParsedSettings = (Vec<u8>, Settings);

/// Handle to the on-disk data files. Clones refer to the same files, so open
/// one store and clone it for every owner instead of opening it twice.

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    resumes: PathBuf,
    history_lock: Arc<Mutex<()>>,
    quality_lock: Arc<Mutex<()>>,
    restore_notice: Option<String>,
    /// The settings as last parsed, with the bytes they came from. The worker
    /// asks several times a second, and parsing is what costs.
    settings_cache: Arc<Mutex<Option<ParsedSettings>>>,
}

/// Written before a restore changes the first file and removed after the last:
/// while it is there, startup puts every file back to these bytes.
#[derive(Serialize, Deserialize)]
struct RestoreJournal {
    files: Vec<JournalFile>,
}

#[derive(Serialize, Deserialize)]
struct JournalFile {
    name: String,
    main: Option<Vec<u8>>,
    bak: Option<Vec<u8>>,
}

/// A file a failed restore could not put back. The app goes on after that, so
/// once such a list is there it counts instead of the marker: only a file that
/// is still as the restore left it is put back.
#[derive(Serialize, Deserialize)]
struct LeftFile {
    name: String,
    old: Option<Vec<u8>>,
    now: Option<Vec<u8>>,
}

/// The three states episode history can be in. Missing and unreadable are
/// never conflated: an unreadable file must be reported, not replaced.
#[derive(Debug)]
pub enum EpisodeHistoryEntry {
    Missing,
    Loaded(crate::history::EpisodeHistory),
    Unreadable(StoreError),
}

/// One locked history read: the entry plus a recovery warning when the
/// records came from `.bak` but repairing the main file failed.
#[derive(Debug)]
pub struct EpisodeHistoryLoad {
    pub entry: EpisodeHistoryEntry,
    pub recovery_warning: Option<String>,
}

/// A failed history transaction, classified so callers can tell "could not
/// read" (proceed with a warning) from "could not save" (stop and say why).
#[derive(Debug)]
pub enum EpisodeHistoryWriteError {
    Unreadable(StoreError),
    Save(StoreError),
}

impl fmt::Display for EpisodeHistoryWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "episode history unreadable: {e}"),
            Self::Save(e) => write!(f, "episode history save failed: {e}"),
        }
    }
}

impl std::error::Error for EpisodeHistoryWriteError {}

impl From<EpisodeHistoryWriteError> for StoreError {
    fn from(e: EpisodeHistoryWriteError) -> Self {
        match e {
            EpisodeHistoryWriteError::Unreadable(e) | EpisodeHistoryWriteError::Save(e) => e,
        }
    }
}

/// What the user watches on the airing calendar. In backups.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CalendarWatch {
    #[serde(default)]
    pub shows: Vec<crate::calendar_model::WatchedShow>,
    /// AniList lookups are off until the user turns them on.
    #[serde(default)]
    pub anilist_enabled: bool,
    /// Followed series the user took the bookmark off: still followed, but
    /// only on the calendar's "All" view.
    #[serde(default)]
    pub hidden_series: Vec<String>,
}

/// Last AniList results. A cache only: not in backups, safe to delete.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CalendarCache {
    #[serde(default)]
    pub episodes: Vec<crate::calendar_model::AiringEpisode>,
    #[serde(default)]
    pub seasonal: Vec<crate::calendar_model::AnilistShow>,
    /// Unix seconds of the last successful fetch; 0 means never.
    #[serde(default)]
    pub fetched_at: u64,
}

/// Quality presets as found on disk, mirroring episode history: missing,
/// loaded, recovered from the spare copy while the main file is corrupt, or
/// unreadable. Only a healthy load (missing or loaded) may reconcile links.
#[derive(Debug)]
pub enum QualityPresetsEntry {
    Missing,
    Loaded(Vec<crate::quality_presets::QualityPreset>),
    Recovered(Vec<crate::quality_presets::QualityPreset>),
    Unreadable(StoreError),
}

/// One locked preset read: the entry plus a warning when the recovered copy
/// could not be written back over the corrupt main file.
#[derive(Debug)]
pub struct QualityPresetsLoad {
    pub entry: QualityPresetsEntry,
    pub warning: Option<String>,
}

/// What the preset step of a restore did, for the summary.
#[derive(Debug)]
pub struct QualityPresetsRestoreOutcome {
    pub replaced: bool,
    pub unreadable: bool,
    pub preserved: Option<PathBuf>,
}

/// One file's main+`.bak` bytes.
pub type FilePairBytes = (Option<Vec<u8>>, Option<Vec<u8>>);

/// Raw main+`.bak` bytes of every file a restore writes, taken before the
/// first write so a failed restore can put all of them back byte for byte.
#[derive(Debug, Clone)]
pub struct RestoreFilesSnapshot {
    files: Vec<RestoreFileSnapshot>,
}

#[derive(Debug, Clone)]
struct RestoreFileSnapshot {
    label: &'static str,
    path: PathBuf,
    bak_path: PathBuf,
    orig_main: Option<Vec<u8>>,
    orig_bak: Option<Vec<u8>>,
}

/// Files that could not be put back after a failed restore, by name.
#[derive(Debug)]
pub struct RestorePutBackError {
    pub failures: Vec<String>,
}

impl fmt::Display for RestorePutBackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "could not be put back: {}", self.failures.join("; "))
    }
}

impl RestoreFilesSnapshot {
    /// Put every file back byte for byte without rotating, skipping files
    /// that already match their snapshot. Every file is tried; failures are
    /// collected by name.
    pub fn restore_all(&self) -> Result<(), RestorePutBackError> {
        let mut failures = Vec::new();
        for f in &self.files {
            if let Err(e) = Store::put_back_file(&f.path, &f.orig_main) {
                failures.push(format!("{} main file ({}): {e}", f.label, f.path.display()));
            }
            if let Err(e) = Store::put_back_file(&f.bak_path, &f.orig_bak) {
                failures.push(format!(
                    "{} backup file ({}): {e}",
                    f.label,
                    f.bak_path.display()
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(RestorePutBackError { failures })
        }
    }

    /// Episode-history bytes from the snapshot (first entry).
    fn history_bytes(&self) -> (&Option<Vec<u8>>, &Option<Vec<u8>>) {
        let f = &self.files[0];
        (&f.orig_main, &f.orig_bak)
    }
}

/// What a locked episode-history restore did, for the caller's summary.
#[derive(Debug, Clone)]
pub struct EpisodeHistoryRestoreOutcome {
    /// The backup carried history and it was written.
    pub replaced: bool,
    /// The current history was unreadable when the restore decided.
    pub unreadable: bool,
    /// Copy kept of an unreadable original that was replaced.
    pub preserved: Option<PathBuf>,
}

/// A failed locked episode-history restore. `Rollback` means the step
/// failed and putting the previous restore files back failed too; every
/// file that could not be put back is named, plus where kept copies are.
#[derive(Debug)]
pub enum EpisodeHistoryRestoreError<E> {
    History(EpisodeHistoryWriteError),
    Step(E),
    Snapshot(StoreError),
    /// The marker of the restore could not be written or removed.
    Journal(StoreError),
    Rollback {
        step: String,
        failures: Vec<String>,
        preserved: Vec<PathBuf>,
    },
}

impl<E: fmt::Display> fmt::Display for EpisodeHistoryRestoreError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::History(e) => write!(f, "{e}"),
            Self::Step(e) => write!(f, "{e}"),
            Self::Snapshot(e) => {
                write!(f, "before restoring, a file could not be read: {e}")
            }
            Self::Journal(e) => write!(f, "nothing was restored, the restore marker failed: {e}"),
            Self::Rollback {
                step,
                failures,
                preserved,
            } => {
                let kept = if preserved.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Copies of damaged originals are kept at: {}.",
                        preserved
                            .iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                write!(
                    f,
                    "restore failed ({step}) and some files could not be put back: {}.{kept} \
                     Check the files before continuing; the next start tries again with \
                     what it can, except for files saved again by then.",
                    failures.join("; ")
                )
            }
        }
    }
}

impl Store {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, StoreError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let resumes = dir.join("resumes");
        fs::create_dir_all(&resumes)?;
        let mut store = Self {
            dir,
            resumes,
            history_lock: Arc::new(Mutex::new(())),
            quality_lock: Arc::new(Mutex::new(())),
            restore_notice: None,
            settings_cache: Arc::default(),
        };
        store.restore_notice = if store.restore_left_path().exists() {
            store.recover_left()?
        } else {
            store.recover_restore()?
        };
        if let Some(notice) = &store.restore_notice {
            log::warn!("store: {notice}");
        }
        Ok(store)
    }

    /// What `open` did about a restore that was cut off, for the user.
    pub fn restore_notice(&self) -> Option<&str> {
        self.restore_notice.as_deref()
    }

    /// Keep what the user should know, mostly about a delete, until it was on screen.
    pub fn save_note(&self, text: &str) -> Result<PathBuf, StoreError> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let nanos = now.unwrap_or_default().as_nanos();
        let path = self.dir.join(format!("removal-{nanos}.note"));
        Self::write_synced(&path, text.as_bytes())?;
        Ok(path)
    }

    /// Notes (see `save_note`) that were never on screen. They come again at
    /// each start until their file is removed.
    pub fn removal_notes(&self) -> Vec<(PathBuf, String)> {
        let files = fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut files: Vec<PathBuf> = files.map(|f| f.path()).collect();
        files.retain(|p| {
            p.extension().is_some_and(|e| e == "note") && Self::file_name(p).starts_with("removal-")
        });
        files.sort();
        let mut notes = Vec::new();
        for path in files {
            match fs::read_to_string(&path) {
                Ok(text) => notes.push((path, text)),
                Err(e) => log::warn!("store: cannot read {}: {e}", path.display()),
            }
        }
        notes
    }

    /// Jobs the VPN kill switch paused, so that a later run resumes exactly
    /// those. An empty list removes the file.
    pub fn save_vpn_paused(&self, ids: &[String]) -> Result<(), StoreError> {
        self.save_or_remove("vpn-paused.json", ids)
    }

    pub fn save_notices(&self, center: &crate::notices::Center) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(center)?;
        Self::write_atomic(&self.dir.join("notifications.json"), &bytes)
    }

    /// A missing or damaged list starts empty: it is only a history.
    pub fn load_notices(&self) -> crate::notices::Center {
        fs::read(self.dir.join("notifications.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn load_vpn_paused(&self) -> Vec<String> {
        self.load_list("vpn-paused.json")
    }

    /// When the app last restarted itself for the VPN (Unix seconds).
    pub fn save_vpn_restarts(&self, times: &[u64]) -> Result<(), StoreError> {
        self.save_or_remove("vpn-restarts.json", times)
    }

    pub fn load_vpn_restarts(&self) -> Vec<u64> {
        self.load_list("vpn-restarts.json")
    }

    fn save_or_remove<T: Serialize>(&self, name: &str, items: &[T]) -> Result<(), StoreError> {
        let path = self.dir.join(name);
        if !items.is_empty() {
            return Self::write_synced(&path, &serde_json::to_vec(items)?);
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn load_list<T: serde::de::DeserializeOwned>(&self, name: &str) -> Vec<T> {
        let path = self.dir.join(name);
        let Ok(Some(bytes)) = Self::read_optional(&path) else {
            return Vec::new();
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("store: {} is damaged, ignored: {e}", path.display());
            Vec::new()
        })
    }

    fn waiting_adds_path(&self) -> PathBuf {
        self.dir.join("waiting-adds.json")
    }

    /// Keep what waits for the Add window for the next start. No spare copy: an
    /// old one would open links again. Sealed, see `sealed`.
    pub fn save_waiting_adds(
        &self,
        waiting: &crate::add_flow::WaitingAdds,
    ) -> Result<(), StoreError> {
        let path = self.waiting_adds_path();
        if !waiting.items.is_empty() {
            let key = sealed::key(&self.waiting_adds_key_path())?;
            let bytes = sealed::seal(&key, &serde_json::to_vec(waiting)?)?;
            return Self::write_synced(&path, &bytes);
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Nothing in there is worth stopping the start for. A file of an older
    /// version is plain text: it is replaced at once, by a rename, so its links
    /// are not lost when that fails.
    pub fn load_waiting_adds(&self) -> crate::add_flow::WaitingAdds {
        use crate::add_flow::{AddItem, WaitingAdds};
        let path = self.waiting_adds_path();
        let Ok(Some(bytes)) = Self::read_optional(&path) else {
            return WaitingAdds::default();
        };
        if sealed::is_sealed(&bytes) {
            let key = fs::read(self.waiting_adds_key_path());
            let plain = key.and_then(|key| sealed::open(&key, &bytes));
            let read = plain.and_then(|plain| Ok(serde_json::from_slice(&plain)?));
            return read.unwrap_or_else(|e| {
                // Aside, as only the key may be what is wrong.
                let aside = path.with_extension("damaged");
                log::warn!(
                    "store: {} cannot be read, moved to {}: {e}",
                    path.display(),
                    aside.display()
                );
                let _ = fs::rename(&path, &aside);
                WaitingAdds::default()
            });
        }
        match serde_json::from_slice::<Vec<AddItem>>(&bytes) {
            Ok(items) => {
                let waiting = WaitingAdds::from(items);
                if let Err(e) = self.save_waiting_adds(&waiting) {
                    log::warn!("store: {} stays plain text: {e}", path.display());
                }
                waiting
            }
            Err(e) => {
                log::warn!("store: {} is damaged, ignored: {e}", path.display());
                let _ = fs::remove_file(&path);
                WaitingAdds::default()
            }
        }
    }

    fn waiting_adds_key_path(&self) -> PathBuf {
        self.dir.join("waiting-adds.key")
    }

    fn restore_journal_path(&self) -> PathBuf {
        self.dir.join("restore-journal.json")
    }

    fn restore_left_path(&self) -> PathBuf {
        self.dir.join("restore-left.json")
    }

    fn file_name(path: &Path) -> String {
        let name = path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn begin_restore(&self, snapshot: &RestoreFilesSnapshot) -> Result<(), StoreError> {
        let files = snapshot.files.iter().map(|f| JournalFile {
            name: Self::file_name(&f.path),
            main: f.orig_main.clone(),
            bak: f.orig_bak.clone(),
        });
        let bytes = serde_json::to_vec(&RestoreJournal {
            files: files.collect(),
        })?;
        let path = self.restore_journal_path();
        // The spare copy first: the marker counts from when the main file is there.
        Self::write_synced(&Self::backup_path(&path), &bytes)?;
        Self::write_synced(&path, &bytes)?;
        Ok(self.sync_dirs()?)
    }

    fn end_restore(&self) -> Result<(), StoreError> {
        self.sync_dirs()?;
        Self::remove_with_backup(&self.restore_journal_path())?;
        self.sync_dirs()?;
        // Last: while the marker is there, this says not to go by it.
        Self::remove_with_backup(&self.restore_left_path())
    }

    /// Put everything back after a restore that failed.
    fn undo_restore(&self, snapshot: &RestoreFilesSnapshot) -> Result<(), RestorePutBackError> {
        let marker = self.restore_journal_path();
        let mut failures = snapshot
            .restore_all()
            .err()
            .map_or(Vec::new(), |e| e.failures);
        if failures.is_empty() {
            match self.end_restore() {
                Ok(()) => return Ok(()),
                Err(e) => failures.push(format!("restore marker ({}): {e}", marker.display())),
            }
        }
        failures.extend(self.leave_restore(snapshot));
        Err(RestorePutBackError { failures })
    }

    /// Prepare the next start to try again; what it will not do is returned.
    fn leave_restore(&self, snapshot: &RestoreFilesSnapshot) -> Option<String> {
        let files = snapshot.files.iter();
        let files = files.flat_map(|f| [(&f.path, &f.orig_main), (&f.bak_path, &f.orig_bak)]);
        let (mut left, mut unreadable) = (Vec::new(), Vec::new());
        for (path, old) in files {
            let name = Self::file_name(path);
            match Self::read_optional(path) {
                Ok(now) if now == *old => {}
                Ok(now) => left.push(LeftFile {
                    name,
                    old: old.clone(),
                    now,
                }),
                // Later it could not be told from one that was saved again.
                Err(_) => unreadable.push(name),
            }
        }
        let marker = self.restore_journal_path();
        let saved = self.save_left(&left);
        if saved.is_ok() && unreadable.is_empty() {
            if let Err(e) = Self::remove_with_backup(&marker) {
                log::warn!("store: cannot remove {}: {e}", marker.display());
            }
            return None;
        }
        let kept = self.keep_marker();
        let kept = match &kept {
            Ok((kept, replaced)) => {
                let kept = format!("what was there before is kept in {}", kept.display());
                match replaced {
                    false => kept,
                    true => format!("{kept}, which replaces an earlier copy"),
                }
            }
            Err(e) => format!("what was there before could not be kept ({e})"),
        };
        Some(match saved {
            Ok(()) => format!(
                "{} cannot be read, so the next start leaves it alone; {kept}",
                unreadable.join(", ")
            ),
            Err(e) if marker.exists() => format!(
                "close the app and delete {}, or the next start undoes what is saved from now on ({e})",
                marker.display()
            ),
            Err(e) => format!("the next start cannot put anything back ({e}); {kept}"),
        })
    }

    /// Set the marker aside for the user: nothing reads it from there. The oldest
    /// copies stay, as the later ones can hold what a failed restore left; true
    /// when the last place was taken and its copy was replaced.
    fn keep_marker(&self) -> Result<(PathBuf, bool), StoreError> {
        const COPIES: usize = 5;
        let marker = self.restore_journal_path();
        let first = marker.with_extension("kept");
        let more = (2..=COPIES).map(|n| self.dir.join(format!("restore-journal-{n}.kept")));
        let mut places: Vec<PathBuf> = std::iter::once(first).chain(more).collect();
        let free = places.iter().position(|p| fs::symlink_metadata(p).is_err());
        let kept = places.swap_remove(free.unwrap_or(COPIES - 1));
        // Renaming works on a full disk, copying while another program reads it.
        fs::rename(&marker, &kept).or_else(|_| fs::copy(&marker, &kept).map(drop))?;
        if let Err(e) = Self::remove_with_backup(&marker) {
            log::warn!("store: cannot remove {}: {e}", marker.display());
        }
        Ok((kept, free.is_none()))
    }

    fn save_left(&self, left: &[LeftFile]) -> Result<(), StoreError> {
        Self::write_synced(&self.restore_left_path(), &serde_json::to_vec(left)?)?;
        Ok(self.sync_dirs()?)
    }

    /// Put back what an earlier restore left, except for what was saved since.
    fn recover_left(&self) -> Result<Option<String>, StoreError> {
        let path = self.restore_left_path();
        let bytes = match Self::read_optional(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(e) => {
                return Ok(Some(format!(
                    "a backup restore had failed, and {} cannot be read ({e}); \
                     the next start tries again",
                    path.display()
                )))
            }
        };
        let mut said = Vec::new();
        let left: Vec<LeftFile> = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            said.push(format!(
                "the list of files to put back is damaged ({e}), so settings, feeds, rules and \
                 shows may be partly from the backup; check them or restore the backup again"
            ));
            Vec::new()
        });
        let known = self.restore_file_paths().into_iter();
        let known: Vec<PathBuf> = known
            .flat_map(|(_, path)| [Self::backup_path(&path), path])
            .collect();
        let (mut back, mut newer, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for file in left {
            let Some(path) = known.iter().find(|p| Self::file_name(p) == file.name) else {
                continue;
            };
            match Self::read_optional(path) {
                Ok(is) if is == file.old => {}
                Ok(is) if is != file.now => newer.push(file.name),
                _ => match Self::put_back_file(path, &file.old) {
                    Ok(()) => back.push(file.name),
                    Err(e) => {
                        log::error!("store: cannot put back {}: {e}", path.display());
                        failed.push(file);
                    }
                },
            }
        }
        if !back.is_empty() {
            said.push(format!("{} put back as before", back.join(", ")));
        }
        if !newer.is_empty() {
            let names = newer.join(", ");
            said.push(format!("{names} saved again since, so not put back"));
        }
        if !failed.is_empty() {
            // The longer list is still right: it skips what is back already.
            if let Err(e) = self.save_left(&failed) {
                log::warn!("store: cannot shorten the list of a failed restore: {e}");
            }
            let names: Vec<_> = failed.into_iter().map(|f| f.name).collect();
            let names = names.join(", ");
            said.push(format!(
                "{names} could not be put back; the next start tries again"
            ));
        } else if let Err(e) = self.end_restore() {
            let marker = self.restore_journal_path();
            said.push(format!(
                "{} cannot be removed ({e}); no backup can be restored until it is gone",
                marker.display()
            ));
        }
        Ok((!said.is_empty()).then(|| format!("a backup restore had failed: {}", said.join("; "))))
    }

    /// Put back what a cut off restore replaced. The restore is never finished
    /// instead: the backup file it came from may be gone.
    fn recover_restore(&self) -> Result<Option<String>, StoreError> {
        let path = self.restore_journal_path();
        let journal = match Self::read_json_with_backup::<RestoreJournal>(&path) {
            Ok(Some(journal)) => journal,
            Ok(None) => {
                Self::remove_with_backup(&path)?;
                return Ok(None);
            }
            Err(StoreError::Corrupt { .. }) => {
                let bytes = Self::read_optional(&path)?.unwrap_or_default();
                let kept = self.keep_damaged_copy("restore-journal", &bytes)?;
                self.end_restore()?;
                return Ok(Some(format!(
                    "restoring a backup was interrupted and could not be undone: settings, feeds, \
                     rules and shows may be partly old and partly new; restore the backup again \
                     (damaged marker kept at {})",
                    kept.display()
                )));
            }
            Err(e) => return Err(e),
        };
        let named = |f: JournalFile| {
            let known = self.restore_file_paths();
            let found = known
                .into_iter()
                .find(|(_, p)| p.file_name() == Some(f.name.as_ref()));
            found.map(|(label, path)| RestoreFileSnapshot {
                label,
                bak_path: Self::backup_path(&path),
                path,
                orig_main: f.main,
                orig_bak: f.bak,
            })
        };
        let files = journal.files.into_iter().filter_map(named).collect();
        RestoreFilesSnapshot { files }.restore_all().map_err(|e| {
            let text = format!("an interrupted backup restore {e}");
            StoreError::Io(io::Error::other(text))
        })?;
        self.end_restore()?;
        Ok(Some(
            "restoring a backup was interrupted, so everything was put back as it was before"
                .to_owned(),
        ))
    }

    fn remove_with_backup(path: &Path) -> Result<(), StoreError> {
        for file in [path, &Self::backup_path(path)] {
            match fs::remove_file(file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn lock_file_path(&self) -> PathBuf {
        self.dir.join(crate::applock::LOCK_FILE)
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
        let bak = Self::backup_path(path);
        // Much is saved again unchanged (the queue order every minute, feeds
        // on every poll): do not wear the disk for that.
        if bak.exists() && fs::read(path).is_ok_and(|now| now == bytes) {
            return Ok(());
        }
        if path.exists() {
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
        let path = self.settings_path();
        // The file is still read each time, so an outside change is seen.
        if let Ok(raw) = fs::read(&path) {
            let mut cache = self
                .settings_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((was, settings)) = cache.as_ref() {
                if *was == raw {
                    return Ok((settings.clone(), None));
                }
            }
            if let Ok(mut settings) = serde_json::from_slice::<Settings>(&raw) {
                settings.quiet.apply_opt_in();
                *cache = Some((raw, settings.clone()));
                return Ok((settings, None));
            }
        }
        // Missing or corrupt: the path with the backup.
        let (settings, restored) = Self::load_json_backup(&path, Settings::default())?;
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
        self.save_entry_caches(&[(feed_id.to_owned(), entries.to_vec())])
    }

    /// [`Self::save_entry_cache`] for several feeds in one write.
    pub fn save_entry_caches(
        &self,
        feeds: &[(String, Vec<CachedEntry>)],
    ) -> Result<(), StoreError> {
        let mut map = self.load_cache_map()?;
        for (feed_id, entries) in feeds {
            let list = map.entry(feed_id.clone()).or_default();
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

    /// Whether the saved resume already holds exactly `data`.
    pub fn resume_is(&self, infohash: &str, data: &[u8]) -> bool {
        check_infohash(infohash).is_ok()
            && fs::read(self.resume_path(infohash)).is_ok_and(|old| old == data)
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

    /// What brings a removed download back. It may hold private tracker keys:
    /// never logged, and not part of backups.
    fn kept_path(&self, infohash: &str) -> Result<PathBuf, StoreError> {
        check_infohash(infohash)?;
        Ok(self.dir.join("kept").join(format!("{infohash}.json")))
    }

    /// Torrents in no episode history: nothing refers to them, so only the
    /// newest stay.
    fn by_hand_path(&self, infohash: &str) -> Result<PathBuf, StoreError> {
        check_infohash(infohash)?;
        let dir = self.dir.join("kept").join("by_hand");
        Ok(dir.join(format!("{infohash}.json")))
    }

    pub fn save_kept(&self, infohash: &str, data: &[u8], by_hand: bool) -> Result<(), StoreError> {
        let (mut path, mut other) = (self.kept_path(infohash)?, self.by_hand_path(infohash)?);
        if by_hand {
            std::mem::swap(&mut path, &mut other);
        }
        fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        Self::write_synced(&path, data)?;
        let _ = fs::remove_file(other);
        if by_hand {
            self.prune_by_hand(&path);
        }
        Ok(())
    }

    fn prune_by_hand(&self, newest: &Path) {
        const COUNT: usize = 100;
        const BYTES: u64 = 64 << 20;
        let len = |path: &Path| fs::metadata(path).map_or(0, |m| m.len());
        let (mut count, mut bytes) = (1, len(newest));
        for path in newest_first(&self.dir.join("kept").join("by_hand")) {
            if path == newest {
                continue;
            }
            let size = len(&path);
            if count >= COUNT || bytes + size > BYTES {
                let _ = fs::remove_file(path);
            } else {
                count += 1;
                bytes += size;
            }
        }
    }

    /// Every removed torrent something is kept for.
    pub fn list_kept(&self) -> Vec<String> {
        let kept = self.dir.join("kept");
        let files = newest_first(&kept)
            .into_iter()
            .chain(newest_first(&kept.join("by_hand")));
        files
            .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
            .collect()
    }

    pub fn load_kept(&self, infohash: &str) -> Option<Vec<u8>> {
        let by_hand = || fs::read(self.by_hand_path(infohash).ok()?).ok();
        fs::read(self.kept_path(infohash).ok()?)
            .ok()
            .or_else(by_hand)
    }

    pub fn remove_kept(&self, infohash: &str) -> Result<(), StoreError> {
        for path in [self.kept_path(infohash)?, self.by_hand_path(infohash)?] {
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// It is added anew, so nothing of the removed one counts any more.
    pub fn forget_by_hand(&self, infohash: &str) {
        if let Ok(path) = self.by_hand_path(infohash) {
            let _ = fs::remove_file(path);
        }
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

    /// All series, sorted by id. Missing file means none yet. Linked shows are
    /// reconciled with their preset in memory, so a save that stopped halfway
    /// (preset written, shows not yet) is repaired by the next load. After a
    /// preset recovery or an unreadable preset file nothing is reconciled:
    /// every show keeps its saved profile and preset link.
    pub fn load_series(&self) -> Result<Vec<Series>, StoreError> {
        let _guard = self.lock_quality();
        self.load_series_locked()
    }

    /// `load_series` for callers already holding the quality lock.
    pub(crate) fn load_series_locked(&self) -> Result<Vec<Series>, StoreError> {
        let mut series: Vec<Series> = self.load_series_map()?.into_values().collect();
        match self.quality_presets_load_locked().entry {
            QualityPresetsEntry::Loaded(presets) => {
                crate::quality_presets::reconcile(&mut series, &presets);
            }
            QualityPresetsEntry::Missing => {
                crate::quality_presets::reconcile(&mut series, &[]);
            }
            QualityPresetsEntry::Recovered(_) => {
                log::warn!(
                    "store: quality presets recovered from their backup copy; linked shows kept as saved"
                );
            }
            QualityPresetsEntry::Unreadable(e) => {
                log::warn!("store: quality presets unreadable ({e}); linked shows kept as saved");
            }
        }
        Ok(series)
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

    fn decision_log_path(&self) -> PathBuf {
        self.dir.join("decision_log.json")
    }

    /// Chronological record of what the poll did.
    pub fn load_decision_log(&self) -> Result<crate::decision_log::DecisionLog, StoreError> {
        Ok(Self::load_json_backup(
            &self.decision_log_path(),
            crate::decision_log::DecisionLog::default(),
        )?
        .0)
    }

    pub fn save_decision_log(
        &self,
        log: &crate::decision_log::DecisionLog,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(log)?;
        Self::write_atomic(&self.decision_log_path(), &bytes)
    }

    fn approvals_path(&self) -> PathBuf {
        self.dir.join("approvals.json")
    }

    /// Releases waiting for the user, and past answers.
    pub fn load_approvals(&self) -> Result<crate::approvals::Approvals, StoreError> {
        Ok(Self::load_json_backup(
            &self.approvals_path(),
            crate::approvals::Approvals::default(),
        )?
        .0)
    }

    pub fn save_approvals(
        &self,
        approvals: &crate::approvals::Approvals,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(approvals)?;
        Self::write_atomic(&self.approvals_path(), &bytes)
    }

    fn quality_presets_path(&self) -> PathBuf {
        self.dir.join("quality_presets.json")
    }

    fn lock_quality(&self) -> std::sync::MutexGuard<'_, ()> {
        self.quality_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Presets as found on disk: a corrupt main file reports the `.bak`
    /// copy as Recovered without rewriting anything. Caller holds the
    /// quality lock.
    fn quality_presets_load_locked(&self) -> QualityPresetsLoad {
        use crate::quality_presets::QualityPreset as Preset;
        let path = self.quality_presets_path();
        let done = |entry, warning| QualityPresetsLoad { entry, warning };
        let bytes = match Self::read_optional(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return done(QualityPresetsEntry::Missing, None),
            Err(e) => return done(QualityPresetsEntry::Unreadable(e), None),
        };
        if let Ok(v) = serde_json::from_slice::<Vec<Preset>>(&bytes) {
            return done(QualityPresetsEntry::Loaded(v), None);
        }
        let bak = Self::backup_path(&path);
        match Self::read_optional(&bak) {
            Ok(Some(bak_bytes)) => match serde_json::from_slice::<Vec<Preset>>(&bak_bytes) {
                Ok(v) => {
                    // No healing write here: while the main file stays
                    // corrupt every load reports Recovered, so linked shows
                    // are never reconciled against this older copy. The
                    // next successful preset save rewrites the main file.
                    let warning = Some(
                        "quality presets were recovered from their backup file because the main preset file is unreadable; linked shows keep their saved values"
                            .to_owned(),
                    );
                    done(QualityPresetsEntry::Recovered(v), warning)
                }
                Err(_) => done(
                    QualityPresetsEntry::Unreadable(StoreError::Corrupt { path }),
                    None,
                ),
            },
            Ok(None) => done(
                QualityPresetsEntry::Unreadable(StoreError::Corrupt { path }),
                None,
            ),
            Err(e) => done(QualityPresetsEntry::Unreadable(e), None),
        }
    }

    /// The one locked read entry point for quality presets.
    pub fn quality_presets_load(&self) -> QualityPresetsLoad {
        let _guard = self.lock_quality();
        self.quality_presets_load_locked()
    }

    /// `quality_presets_load` without the warning, for callers already
    /// holding the quality lock.
    pub(crate) fn quality_presets_entry_locked(&self) -> QualityPresetsEntry {
        self.quality_presets_load_locked().entry
    }

    fn presets_of(
        entry: QualityPresetsEntry,
    ) -> Result<Vec<crate::quality_presets::QualityPreset>, StoreError> {
        match entry {
            QualityPresetsEntry::Missing => Ok(Vec::new()),
            QualityPresetsEntry::Loaded(v) | QualityPresetsEntry::Recovered(v) => Ok(v),
            QualityPresetsEntry::Unreadable(e) => Err(e),
        }
    }

    /// Reusable quality presets (PT-07). Missing file means none yet; a
    /// corrupt main file loads its `.bak` copy; unreadable is an error.
    pub fn load_quality_presets(
        &self,
    ) -> Result<Vec<crate::quality_presets::QualityPreset>, StoreError> {
        Self::presets_of(self.quality_presets_load().entry)
    }

    /// `load_quality_presets` for callers already holding the quality lock.
    pub(crate) fn load_quality_presets_locked(
        &self,
    ) -> Result<Vec<crate::quality_presets::QualityPreset>, StoreError> {
        Self::presets_of(self.quality_presets_entry_locked())
    }

    /// Write preset bytes, rotating the current main file to `.bak` only
    /// when it parses: a corrupt main file must never overwrite a good
    /// `.bak` (same guard as episode history).
    fn write_quality_presets(&self, bytes: &[u8]) -> Result<(), StoreError> {
        let path = self.quality_presets_path();
        let rotate = fs::read(&path)
            .map(|cur| {
                serde_json::from_slice::<Vec<crate::quality_presets::QualityPreset>>(&cur).is_ok()
            })
            .unwrap_or(false);
        if rotate {
            Self::write_atomic(&path, bytes)
        } else {
            Self::write_synced(&path, bytes)
        }
    }

    pub fn save_quality_presets(
        &self,
        presets: &[crate::quality_presets::QualityPreset],
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(presets)?;
        self.write_quality_presets(&bytes)
    }

    /// Serializes quality-preset transactions (preset file + linked shows).
    pub(crate) fn quality_lock(&self) -> &Mutex<()> {
        &self.quality_lock
    }

    /// Set damaged bytes aside under a name that never overwrites an older
    /// copy: `<stem>.unreadable-<unix time>.json`, numbered when taken. If
    /// identical bytes are already kept, that copy is reused as-is.
    fn keep_damaged_copy(&self, stem: &str, bytes: &[u8]) -> Result<PathBuf, StoreError> {
        let prefix = format!("{stem}.unreadable");
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name.starts_with(&prefix)
                    && name.ends_with(".json")
                    && fs::read(&path).is_ok_and(|b| b == bytes)
                {
                    return Ok(path);
                }
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut candidate = self.dir.join(format!("{stem}.unreadable-{now}.json"));
        let mut n = 2;
        while candidate.exists() {
            candidate = self.dir.join(format!("{stem}.unreadable-{now}-{n}.json"));
            n += 1;
        }
        Self::write_synced(&candidate, bytes)?;
        Ok(candidate)
    }

    /// Copy the current preset main file aside (for repair), returning the
    /// copy's path. Caller holds the quality lock.
    pub(crate) fn preserve_quality_presets_main(&self) -> Result<Option<PathBuf>, StoreError> {
        let path = self.quality_presets_path();
        match Self::read_optional(&path)? {
            Some(bytes) => Ok(Some(self.keep_damaged_copy("quality_presets", &bytes)?)),
            None => Ok(None),
        }
    }

    /// The preset step of a restore, under the quality lock: keep a copy of
    /// an unreadable main file when replacing it, then write the backup's
    /// presets (when it carries any). Rollback of a failed restore is the
    /// caller's snapshot, not this step's.
    pub fn restore_quality_presets_step(
        &self,
        presets: Option<&[crate::quality_presets::QualityPreset]>,
        kept: &mut Vec<PathBuf>,
    ) -> Result<QualityPresetsRestoreOutcome, StoreError> {
        let _guard = self.lock_quality();
        let path = self.quality_presets_path();
        let bak_path = Self::backup_path(&path);
        let orig_main = Self::read_optional(&path)?;
        let orig_bak = Self::read_optional(&bak_path)?;
        let parse = |b: &[u8]| {
            serde_json::from_slice::<Vec<crate::quality_presets::QualityPreset>>(b).is_ok()
        };
        let readable = match &orig_main {
            None => true,
            Some(b) => parse(b) || orig_bak.as_deref().is_some_and(parse),
        };
        let unreadable = !readable && orig_main.is_some();
        // Also keep a copy of a corrupt main file when only `.bak` is good.
        let main_corrupt = orig_main.as_deref().is_some_and(|b| !parse(b));
        let preserved = if (unreadable || main_corrupt) && presets.is_some() {
            if let Some(bytes) = &orig_main {
                let copy = self.keep_damaged_copy("quality_presets", bytes)?;
                // Recorded as soon as written, so a failed preset write
                // further down can still report where the copy is.
                kept.push(copy.clone());
                Some(copy)
            } else {
                None
            }
        } else {
            None
        };
        let outcome = QualityPresetsRestoreOutcome {
            replaced: presets.is_some(),
            unreadable,
            preserved,
        };
        if let Some(p) = presets {
            let bytes = serde_json::to_vec_pretty(p)?;
            self.write_quality_presets(&bytes)?;
        }
        Ok(outcome)
    }

    fn episode_history_path(&self) -> PathBuf {
        self.dir.join("episode_history.json")
    }

    fn lock_history(&self) -> std::sync::MutexGuard<'_, ()> {
        self.history_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read episode history under the shared lock, healing the main file
    /// from `.bak` when only the main copy is corrupt. The one locked entry
    /// point for reading history; missing and unreadable stay distinct.
    pub fn episode_history_entry(&self) -> EpisodeHistoryEntry {
        self.episode_history_load().entry
    }

    /// Like `episode_history_entry`, plus a recovery warning when the
    /// records were recovered from `.bak` but the main file could not be
    /// repaired. The loaded records are still usable.
    pub fn episode_history_load(&self) -> EpisodeHistoryLoad {
        let _guard = self.lock_history();
        self.episode_history_load_locked()
    }

    fn episode_history_entry_locked(&self) -> EpisodeHistoryEntry {
        self.episode_history_load_locked().entry
    }

    fn episode_history_load_locked(&self) -> EpisodeHistoryLoad {
        use crate::history::EpisodeHistory as History;
        let path = self.episode_history_path();
        let done = |entry, recovery_warning| EpisodeHistoryLoad {
            entry,
            recovery_warning,
        };
        let bytes = match Self::read_optional(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return done(EpisodeHistoryEntry::Missing, None),
            Err(e) => return done(EpisodeHistoryEntry::Unreadable(e), None),
        };
        if let Ok(value) = serde_json::from_slice::<History>(&bytes) {
            return done(EpisodeHistoryEntry::Loaded(value), None);
        }
        let bak = Self::backup_path(&path);
        match Self::read_optional(&bak) {
            Ok(Some(bak_bytes)) => match serde_json::from_slice::<History>(&bak_bytes) {
                Ok(value) => {
                    // Heal under the lock so no writer can interleave.
                    let recovery_warning = match Self::write_synced(&path, &bak_bytes) {
                        Ok(()) => None,
                        Err(e) => {
                            log::warn!("store: could not heal {} from backup: {e}", path.display());
                            Some(format!(
                                "episode history was recovered from its backup file, but the main history file could not be repaired: {e}"
                            ))
                        }
                    };
                    done(EpisodeHistoryEntry::Loaded(value), recovery_warning)
                }
                Err(_) => done(
                    EpisodeHistoryEntry::Unreadable(StoreError::Corrupt { path }),
                    None,
                ),
            },
            Ok(None) => done(
                EpisodeHistoryEntry::Unreadable(StoreError::Corrupt { path }),
                None,
            ),
            Err(e) => done(EpisodeHistoryEntry::Unreadable(e), None),
        }
    }

    /// Write history bytes, rotating the current main file to `.bak` only
    /// when it parses: a corrupt main file must never overwrite a good
    /// `.bak`. Caller holds the history lock.
    fn write_episode_history(&self, bytes: &[u8]) -> Result<(), StoreError> {
        let path = self.episode_history_path();
        let rotate = fs::read(&path)
            .map(|cur| serde_json::from_slice::<crate::history::EpisodeHistory>(&cur).is_ok())
            .unwrap_or(false);
        if rotate {
            Self::write_atomic(&path, bytes)
        } else {
            Self::write_synced(&path, bytes)
        }
    }

    fn load_history_locked(
        &self,
    ) -> Result<(crate::history::EpisodeHistory, bool), EpisodeHistoryWriteError> {
        match self.episode_history_entry_locked() {
            EpisodeHistoryEntry::Missing => Ok((crate::history::EpisodeHistory::default(), true)),
            EpisodeHistoryEntry::Loaded(h) => Ok((h, false)),
            EpisodeHistoryEntry::Unreadable(e) => Err(EpisodeHistoryWriteError::Unreadable(e)),
        }
    }

    /// The one serialized load-apply-save path for episode history: locks,
    /// loads the latest state, applies `apply`, and saves only when it
    /// reports a change. Missing loads as empty; unreadable errors and is
    /// never overwritten. Callers must not do slow I/O inside `apply`.
    pub fn transact_episode_history(
        &self,
        apply: impl FnOnce(&mut crate::history::EpisodeHistory) -> bool,
    ) -> Result<bool, EpisodeHistoryWriteError> {
        self.transact_episode_history_entry(|history, _was_missing| apply(history))
    }

    /// Like `transact_episode_history`, but `apply` also learns whether the
    /// file was missing (decided inside the lock, so seeding-on-missing
    /// decisions cannot race a concurrent write).
    pub fn transact_episode_history_entry(
        &self,
        apply: impl FnOnce(&mut crate::history::EpisodeHistory, bool) -> bool,
    ) -> Result<bool, EpisodeHistoryWriteError> {
        let _guard = self.lock_history();
        let (mut history, was_missing) = self.load_history_locked()?;
        if !apply(&mut history, was_missing) {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&history)
            .map_err(|e| EpisodeHistoryWriteError::Save(StoreError::Json(e)))?;
        self.write_episode_history(&bytes)
            .map_err(EpisodeHistoryWriteError::Save)?;
        Ok(true)
    }

    /// Restore episode history as one locked operation: snapshot every file
    /// the restore writes, decide the current history state from those
    /// bytes, write the backup's history (or seed for an older backup), then
    /// run `rest` for the remaining restore files, still holding the lock.
    /// `rest` must not take the history, engine or shared store lock (the
    /// restore's preset step takes the leaf quality lock). On any failure
    /// every snapshotted file is put back byte for byte without rotating.
    pub fn restore_episode_history_with<E: fmt::Display>(
        &self,
        from_backup: Option<&crate::history::EpisodeHistory>,
        seed_series: &[Series],
        rest: impl FnOnce(&mut Vec<PathBuf>) -> Result<(), E>,
    ) -> Result<EpisodeHistoryRestoreOutcome, EpisodeHistoryRestoreError<E>> {
        let _guard = self.lock_history();
        // One that could not be undone earlier still has the only good copy.
        self.recover_left()
            .map_err(EpisodeHistoryRestoreError::Journal)?;
        for path in [self.restore_left_path(), self.restore_journal_path()] {
            if path.exists() {
                let text = format!("{} of an earlier restore is still there", path.display());
                let e = StoreError::Io(io::Error::other(text));
                return Err(EpisodeHistoryRestoreError::Journal(e));
            }
        }
        let snapshot = self
            .snapshot_restore_files()
            .map_err(EpisodeHistoryRestoreError::Snapshot)?;
        let path = self.episode_history_path();
        let (orig_main, orig_bak) = snapshot.history_bytes();
        let orig_main = orig_main.clone();
        let orig_bak = orig_bak.clone();
        let parse = |bytes: &[u8]| serde_json::from_slice::<crate::history::EpisodeHistory>(bytes);
        let entry = match &orig_main {
            None => EpisodeHistoryEntry::Missing,
            Some(bytes) => match parse(bytes) {
                Ok(h) => EpisodeHistoryEntry::Loaded(h),
                Err(_) => match orig_bak.as_deref().and_then(|b| parse(b).ok()) {
                    Some(h) => EpisodeHistoryEntry::Loaded(h),
                    None => {
                        EpisodeHistoryEntry::Unreadable(StoreError::Corrupt { path: path.clone() })
                    }
                },
            },
        };
        let unreadable = matches!(entry, EpisodeHistoryEntry::Unreadable(_));
        let preserved = if unreadable && from_backup.is_some() {
            if let Some(bytes) = &orig_main {
                Some(
                    self.keep_damaged_copy("episode_history", bytes)
                        .map_err(|e| {
                            EpisodeHistoryRestoreError::History(EpisodeHistoryWriteError::Save(e))
                        })?,
                )
            } else {
                None
            }
        } else {
            None
        };
        let undo = || self.undo_restore(&snapshot);
        if let Err(e) = self.begin_restore(&snapshot) {
            return Err(match undo() {
                Ok(()) => EpisodeHistoryRestoreError::Journal(e),
                Err(re) => EpisodeHistoryRestoreError::Rollback {
                    step: e.to_string(),
                    failures: re.failures,
                    preserved: preserved.into_iter().collect(),
                },
            });
        }
        let mut touched = false;
        let step3: Result<(), EpisodeHistoryWriteError> = (|| {
            match from_backup {
                Some(history) => {
                    touched = true;
                    let bytes = serde_json::to_vec_pretty(history)
                        .map_err(|e| EpisodeHistoryWriteError::Save(StoreError::Json(e)))?;
                    self.write_episode_history(&bytes)
                        .map_err(EpisodeHistoryWriteError::Save)?;
                }
                None => {
                    if !unreadable {
                        let mut history = match entry {
                            EpisodeHistoryEntry::Loaded(h) => h,
                            _ => crate::history::EpisodeHistory::default(),
                        };
                        if history.seed_from_series(seed_series) {
                            touched = true;
                            let bytes = serde_json::to_vec_pretty(&history)
                                .map_err(|e| EpisodeHistoryWriteError::Save(StoreError::Json(e)))?;
                            self.write_episode_history(&bytes)
                                .map_err(EpisodeHistoryWriteError::Save)?;
                        }
                    }
                }
            }
            Ok(())
        })();
        // Kept-copy paths for the rollback report: only copies this attempt
        // actually wrote or reused (history above, the rest pushes its own).
        let preserved_copies = |kept: &[PathBuf]| {
            let mut v: Vec<PathBuf> = preserved.iter().cloned().collect();
            v.extend(kept.iter().cloned());
            v
        };
        if let Err(he) = step3 {
            return match undo() {
                Ok(()) => Err(EpisodeHistoryRestoreError::History(he)),
                Err(re) => Err(EpisodeHistoryRestoreError::Rollback {
                    step: he.to_string(),
                    failures: re.failures,
                    preserved: preserved_copies(&[]),
                }),
            };
        }
        let mut kept_copies: Vec<PathBuf> = Vec::new();
        match rest(&mut kept_copies) {
            Ok(()) => match self.end_restore() {
                Ok(()) => Ok(EpisodeHistoryRestoreOutcome {
                    replaced: from_backup.is_some(),
                    unreadable,
                    preserved,
                }),
                // The next start would undo it, so undo it now.
                Err(e) => match undo() {
                    Ok(()) => Err(EpisodeHistoryRestoreError::Journal(e)),
                    Err(re) => Err(EpisodeHistoryRestoreError::Rollback {
                        step: e.to_string(),
                        failures: re.failures,
                        preserved: preserved_copies(&kept_copies),
                    }),
                },
            },
            Err(e) => match undo() {
                Ok(()) => Err(EpisodeHistoryRestoreError::Step(e)),
                Err(re) => Err(EpisodeHistoryRestoreError::Rollback {
                    step: e.to_string(),
                    failures: re.failures,
                    preserved: preserved_copies(&kept_copies),
                }),
            },
        }
    }

    pub(crate) fn series_file_path(&self) -> PathBuf {
        self.series_path()
    }

    /// Snapshot one file's main+`.bak` bytes for a later byte-exact
    /// put-back (see `restore_file_pair`).
    pub(crate) fn snapshot_file_pair(&self, path: &Path) -> Result<FilePairBytes, StoreError> {
        Ok((
            Self::read_optional(path)?,
            Self::read_optional(&Self::backup_path(path))?,
        ))
    }

    /// Put one file's main+`.bak` back to a `snapshot_file_pair`, skipping
    /// files that already match. Both are always attempted; every failure
    /// is reported by name.
    pub(crate) fn restore_file_pair(
        &self,
        path: &Path,
        orig: &FilePairBytes,
    ) -> Result<(), RestorePutBackError> {
        let mut failures = Vec::new();
        if let Err(e) = Self::put_back_file(path, &orig.0) {
            failures.push(format!(
                "followed shows main file ({}): {e}",
                path.display()
            ));
        }
        let bak_path = Self::backup_path(path);
        if let Err(e) = Self::put_back_file(&bak_path, &orig.1) {
            failures.push(format!(
                "followed shows backup file ({}): {e}",
                bak_path.display()
            ));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(RestorePutBackError { failures })
        }
    }

    /// Every file a restore writes, in write order, with the label used in
    /// rollback reports. History is first (its bytes decide the entry).
    fn restore_file_paths(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("episode history", self.episode_history_path()),
            ("quality presets", self.quality_presets_path()),
            ("followed shows", self.series_path()),
            ("settings", self.settings_path()),
            ("feeds", self.feeds_path()),
            ("rules", self.rules_path()),
            ("release picks", self.picks_path()),
            ("tags", self.tags_path()),
            ("calendar watch", self.calendar_watch_path()),
        ]
    }

    /// Read the raw bytes of the main file and `.bak` of every file a
    /// restore writes. A file that exists but cannot be read is an error,
    /// reported before anything changes.
    pub fn snapshot_restore_files(&self) -> Result<RestoreFilesSnapshot, StoreError> {
        // Name the file in a read error: "cannot be read" alone does not say
        // which of the eight files stopped the restore.
        let read_named = |p: &Path| {
            Self::read_optional(p).map_err(|e| match e {
                StoreError::Io(ioe) => StoreError::Io(io::Error::new(
                    ioe.kind(),
                    format!("{}: {ioe}", p.display()),
                )),
                other => other,
            })
        };
        let mut files = Vec::new();
        for (label, path) in self.restore_file_paths() {
            let bak_path = Self::backup_path(&path);
            files.push(RestoreFileSnapshot {
                label,
                orig_main: read_named(&path)?,
                orig_bak: read_named(&bak_path)?,
                path,
                bak_path,
            });
        }
        Ok(RestoreFilesSnapshot { files })
    }

    /// Put one file back to its snapshotted bytes (or remove it when it did
    /// not exist), without rotating. A file that already matches is left
    /// untouched, so a blocked temp file cannot fail a no-op put-back.
    fn put_back_file(path: &Path, orig: &Option<Vec<u8>>) -> Result<(), StoreError> {
        if Self::read_optional(path)? == *orig {
            return Ok(());
        }
        match orig {
            Some(bytes) => Self::write_synced(path, bytes),
            None => match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(StoreError::Io(e)),
            },
        }
    }

    fn calendar_watch_path(&self) -> PathBuf {
        self.dir.join("calendar_watch.json")
    }

    fn calendar_cache_path(&self) -> PathBuf {
        self.dir.join("calendar_cache.json")
    }

    /// Read a JSON file without ever writing: missing gives `None`, a corrupt
    /// main file falls back to a good `.bak`, and when neither parses the
    /// error names the file (the bytes stay as they are). The flag is true
    /// when the value came from the `.bak`.
    fn read_json_readonly<T: DeserializeOwned>(
        path: &Path,
    ) -> Result<Option<(T, bool)>, StoreError> {
        let Some(bytes) = Self::read_optional(path)? else {
            return Ok(None);
        };
        if let Ok(v) = serde_json::from_slice::<T>(&bytes) {
            return Ok(Some((v, false)));
        }
        log::warn!(
            "store: {} is corrupt; trying its backup copy",
            path.display()
        );
        match Self::read_optional(&Self::backup_path(path))? {
            Some(b) => serde_json::from_slice::<T>(&b)
                .map(|v| Some((v, true)))
                .map_err(|_| StoreError::Corrupt {
                    path: path.to_path_buf(),
                }),
            None => Err(StoreError::Corrupt {
                path: path.to_path_buf(),
            }),
        }
    }

    /// Save keeping the `.bak` of the last good file. A corrupt main file is
    /// first set aside as `<stem>.unreadable-*.json`, and never rotated over
    /// a good `.bak`.
    fn write_json_guarded<T: DeserializeOwned + Serialize>(
        &self,
        stem: &str,
        path: &Path,
        value: &T,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(value)?;
        match fs::read(path) {
            Ok(cur) if serde_json::from_slice::<T>(&cur).is_ok() => {
                Self::write_atomic(path, &bytes)
            }
            Ok(cur) => {
                self.keep_damaged_copy(stem, &cur)?;
                Self::write_synced(path, &bytes)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::write_synced(path, &bytes),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    /// Calendar shows and the AniList switch. Missing file means defaults
    /// (nothing watched, AniList off); corrupt with no good `.bak` is an
    /// error and the file is left alone. The `.bak` may be from before AniList
    /// was turned off, so a list recovered from it always has AniList off.
    pub fn load_calendar_watch(&self) -> Result<CalendarWatch, StoreError> {
        let found = Self::read_json_readonly::<CalendarWatch>(&self.calendar_watch_path())?;
        let (mut watch, recovered) = found.unwrap_or_default();
        watch.anilist_enabled &= !recovered;
        Ok(watch)
    }

    pub fn save_calendar_watch(&self, watch: &CalendarWatch) -> Result<(), StoreError> {
        self.write_json_guarded("calendar_watch", &self.calendar_watch_path(), watch)
    }

    pub fn load_calendar_cache(&self) -> Result<CalendarCache, StoreError> {
        let found = Self::read_json_readonly::<CalendarCache>(&self.calendar_cache_path())?;
        Ok(found.unwrap_or_default().0)
    }

    pub fn save_calendar_cache(&self, cache: &CalendarCache) -> Result<(), StoreError> {
        self.write_json_guarded("calendar_cache", &self.calendar_cache_path(), cache)
    }

    fn feed_health_path(&self) -> PathBuf {
        self.dir.join("feed_health.json")
    }

    /// How the last refreshes of each feed went, by feed id.
    pub fn load_feed_health(
        &self,
    ) -> Result<BTreeMap<String, crate::feed_health::FeedHealth>, StoreError> {
        Ok(Self::read_json_with_backup(&self.feed_health_path())?.unwrap_or_default())
    }

    pub fn save_feed_health(
        &self,
        health: &BTreeMap<String, crate::feed_health::FeedHealth>,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec_pretty(health)?;
        Self::write_atomic(&self.feed_health_path(), &bytes)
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

    /// The renames of the resume and the journal are on disk after this.
    pub(crate) fn sync_dirs(&self) -> io::Result<()> {
        crate::relocation::sync_dir(&self.dir)?;
        crate::relocation::sync_dir(&self.resumes)
    }

    pub fn clear_relocation_journal(&self) -> Result<(), StoreError> {
        Self::remove_with_backup(&self.relocation_journal_path())
    }

    fn library_journal_path(&self) -> PathBuf {
        self.dir.join("library-journal.json")
    }

    pub(crate) fn load_library_journal(
        &self,
    ) -> Result<Option<crate::organize::Journal>, StoreError> {
        let path = self.library_journal_path();
        let bytes = Self::read_optional(&path)?;
        let journal = bytes.map(|bytes| serde_json::from_slice(&bytes));
        journal
            .transpose()
            .map_err(|_| StoreError::Corrupt { path })
    }

    /// `None` when no copy is under way.
    pub(crate) fn save_library_journal(
        &self,
        journal: Option<&crate::organize::Journal>,
    ) -> Result<(), StoreError> {
        let path = self.library_journal_path();
        let Some(journal) = journal else {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        };
        Self::write_synced(&path, &serde_json::to_vec_pretty(journal)?)
    }

    fn on_disk_path(&self) -> PathBuf {
        self.dir.join("episodes_on_disk.json")
    }

    pub(crate) fn load_on_disk(&self) -> Result<crate::on_disk::OnDisk, StoreError> {
        Ok(Self::load_json_backup(&self.on_disk_path(), crate::on_disk::OnDisk::default())?.0)
    }

    pub(crate) fn save_on_disk(&self, saved: &crate::on_disk::OnDisk) -> Result<(), StoreError> {
        Self::write_atomic(&self.on_disk_path(), &serde_json::to_vec_pretty(saved)?)
    }

    fn library_folders_path(&self) -> PathBuf {
        self.dir.join("library_folders.json")
    }

    /// Damaged is an error, not a reason to take an older copy: see
    /// `LibraryFolders::load`.
    pub(crate) fn load_library_folders(
        &self,
    ) -> Result<crate::library_folders::LibraryFolders, StoreError> {
        let path = self.library_folders_path();
        let Some(bytes) = Self::read_optional(&path)? else {
            return Ok(Default::default());
        };
        serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt { path })
    }

    pub(crate) fn save_library_folders(
        &self,
        folders: &crate::library_folders::LibraryFolders,
    ) -> Result<(), StoreError> {
        Self::write_synced(
            &self.library_folders_path(),
            &serde_json::to_vec_pretty(folders)?,
        )
    }

    pub(crate) fn put_library_folders_aside(&self) -> io::Result<()> {
        let path = self.library_folders_path();
        fs::rename(&path, path.with_extension("json.damaged"))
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
