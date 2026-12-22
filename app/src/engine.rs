use crate::peersession::ListedFile;
use crate::store::{Settings, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub enum EngineError {
    UnknownId(String),
    Duplicate(String),
    BadResume(String),
    /// Backend cannot start this job yet (for example a magnet without
    /// metadata). Not an error: the job stays queued and is retried.
    NotReady(String),
    Backend(String),
    Store(StoreError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::UnknownId(id) => write!(f, "unknown job: {id}"),
            EngineError::Duplicate(id) => write!(f, "job already exists: {id}"),
            EngineError::BadResume(id) => write!(f, "unreadable resume for job: {id}"),
            EngineError::NotReady(id) => write!(f, "waiting for metadata: {id}"),
            EngineError::Backend(e) => write!(f, "backend error: {e}"),
            EngineError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EngineError::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<StoreError> for EngineError {
    fn from(e: StoreError) -> Self {
        EngineError::Store(e)
    }
}

impl From<serde_json::Error> for EngineError {
    fn from(e: serde_json::Error) -> Self {
        EngineError::Store(StoreError::Json(e))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Active,
    Checking,
    Paused,
    Done,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub size_bytes: u64,
    pub progress: f32,
    pub down_speed: u64,
    pub up_speed: u64,
    pub peers: u32,
    pub eta_secs: Option<u64>,
    pub state: JobState,
    pub error: Option<String>,
    pub uploaded_total: u64,
    /// Bytes of this torrent already on disk (verified pieces).
    pub downloaded_bytes: u64,
    /// Raw bytes received from peers this backend session (excludes data
    /// already present on disk before the handle started).
    pub fetched_bytes: u64,
    pub ratio: f32,
    pub added_at: u64,
}

/// One connected peer: the snapshot exposes byte totals, not speeds.
#[derive(Debug, Clone)]
pub struct PeerRow {
    pub addr: String,
    /// ISO country code from the optional GeoIP database, or "-".
    pub country: String,
    pub client: String,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub port: u16,
    pub connection: String,
    pub flags: String,
}

#[derive(Debug, Clone)]
pub struct FileInfo {
    pub index: usize,
    pub name: String,
    pub size: u64,
    pub progress: f32,
    pub included: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerRow {
    pub url: String,
    pub tier: u32,
    pub protocol: String,
    pub status: String,
    pub peers: Option<u32>,
    pub seeds: Option<u32>,
    pub leeches: Option<u32>,
    pub downloaded: Option<u32>,
    pub message: String,
    pub next_announce: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct JobDetails {
    pub job: Job,
    pub peers: Vec<PeerRow>,
    pub files: Vec<FileInfo>,
    pub save_dir: String,
    pub uploaded_total: u64,
    pub trackers: Vec<TrackerRow>,
    pub content_dir: String,
    /// True when the content shares the save root: `NoSubfolder` always,
    /// single-file `Original` (nothing to wrap in a folder).
    pub flat: bool,
    /// Torrent info hash (hex).
    pub info_hash: String,
    /// Have-bitfield; `None` while metadata is unresolved.
    pub pieces: Option<PieceBitfield>,
    /// Comment-style metadata; `None` for magnets without resolved bytes.
    pub meta: Option<TorrentMeta>,
    /// Seconds the job has been admitted with a backend handle.
    pub active_secs: u64,
    /// Seconds spent in `Done` (seeding).
    pub seeded_secs: u64,
    /// Payload bytes downloaded, this session and across sessions.
    pub downloaded_session: u64,
    pub downloaded_total: u64,
    /// Uploaded bytes this session (backend counter).
    pub uploaded_session: u64,
    /// Connected seeders and total peers seen (from the live snapshot).
    pub seeds: u32,
    pub peers_seen: u32,
    /// Unix time the job finished, if it has.
    pub completed_at: Option<u64>,
    /// Global speed caps in KiB/s; 0 means unlimited.
    pub down_limit_kbps: u32,
    pub up_limit_kbps: u32,
    /// Per-torrent peer cap currently applied.
    pub peer_limit: u32,
    /// Fetched-but-discarded bytes (see `TorrentStats::wasted_bytes`).
    pub wasted_bytes: u64,
}

/// Per-torrent overrides of the global speed caps and seed ratio goal.
/// Zero means "use the global setting" for every field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TorrentLimits {
    /// Download cap in KiB/s.
    #[serde(default)]
    pub down_kbps: u32,
    /// Upload cap in KiB/s.
    #[serde(default)]
    pub up_kbps: u32,
    /// Seed-to-ratio goal for this torrent.
    #[serde(default)]
    pub ratio: f32,
}

impl TorrentLimits {
    pub fn is_default(&self) -> bool {
        self.down_kbps == 0 && self.up_kbps == 0 && self.ratio <= 0.0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EngineCaps {
    pub per_torrent: u32,
    pub total: u32,
    pub max_active: u32,
}

impl EngineCaps {
    pub const MAX_PEERS: u32 = 1000;
    pub const MAX_ACTIVE: u32 = 50;

    pub fn clamped(self) -> Self {
        let per_torrent = self.per_torrent.clamp(1, Self::MAX_PEERS);
        Self {
            per_torrent,
            total: self.total.clamp(per_torrent, Self::MAX_PEERS),
            max_active: self.max_active.clamp(1, Self::MAX_ACTIVE),
        }
    }
}

impl From<&Settings> for EngineCaps {
    fn from(s: &Settings) -> Self {
        // Hand-edited settings.json must not stall admission or exceed one
        // UI slot / the per-torrent allowance.
        Self {
            per_torrent: s.per_torrent_cap,
            total: s.total_cap,
            max_active: s.max_active,
        }
        .clamped()
    }
}

#[derive(Debug, Clone, Default)]
pub struct TorrentStats {
    pub size_bytes: u64,
    pub downloaded_bytes: u64,
    /// Raw bytes fetched from peers by the current live handle.
    pub fetched_bytes: u64,
    pub down_speed: u64,
    pub up_speed: u64,
    pub peers: u32,
    /// Connected seeders (subset of `peers`).
    pub seeds: u32,
    /// Total peers seen (connected or not).
    pub peers_seen: u32,
    /// Fetched-but-discarded bytes (fetched minus hash-checked); includes
    /// in-flight chunks, so it is an upper bound, not exact waste.
    pub wasted_bytes: u64,
}

/// One have-bit per piece plus the default piece length in bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PieceBitfield {
    pub have: Vec<bool>,
    pub piece_length: u32,
}

/// Comment-style metadata parsed from the remembered `.torrent` bytes.
#[derive(Debug, Clone, Default)]
pub struct TorrentMeta {
    pub comment: Option<String>,
    pub created_by: Option<String>,
    pub creation_date: Option<u64>,
}

/// Where and how a new torrent is added. Passed to the backend right before
/// `add_torrent`/`restore_torrent` so options apply from the first byte:
/// paused, file selection and priorities never start a full download first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddSpec {
    /// Chosen save folder (may be empty: backend default).
    pub output_dir: String,
    /// Single per-torrent folder name inside `output_dir`.
    pub folder: String,
    /// Sorted file indices to download; `None` means all files.
    pub only_files: Option<Vec<usize>>,
    pub file_priorities: Option<Vec<usize>>,
}

/// Per-add options. Defaults are "start now, all files, default order".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddOptions {
    pub paused: bool,
    pub only_files: Option<HashSet<usize>>,
    pub priorities: Option<Vec<usize>>,
    /// Where the content lands. `Subfolder` is the historical behavior.
    pub layout: crate::store::ContentLayout,
}

/// Folder for one add inside `output_dir` when the file count is not
/// known yet (dialog previews): `Original` keeps the empty marker,
/// `Subfolder` wraps in a torrent-named folder, `NoSubfolder` targets the
/// dir itself. Admission resolves `Original` to a real folder for
/// multi-file torrents (see `original_folder_for`).
pub fn folder_for_layout(
    layout: crate::store::ContentLayout,
    name: &str,
    infohash: &str,
) -> String {
    use crate::store::ContentLayout;
    match layout {
        ContentLayout::Original => String::new(),
        ContentLayout::Subfolder => data_folder_name(name, infohash),
        ContentLayout::NoSubfolder => ".".to_owned(),
    }
}

/// True when a job's content shares the save root, so deletion must pick
/// files instead of removing a folder: `NoSubfolder` always, `Original`
/// only for single-file torrents. Unknown file counts fall back to the
/// folder marker ("" and "." are both root-level).
pub fn is_flat_layout(
    layout: crate::store::ContentLayout,
    folder: &str,
    file_count: Option<usize>,
) -> bool {
    use crate::store::ContentLayout;
    match layout {
        ContentLayout::NoSubfolder => true,
        ContentLayout::Subfolder => false,
        ContentLayout::Original => match file_count {
            Some(1) => true,
            Some(_) => false,
            None => folder.is_empty() || folder == ".",
        },
    }
}

/// Directory holding one job's content: `output_dir` joined with the
/// per-torrent `folder`, unless the folder is "." or empty (flat layout).
pub fn content_dir(output_dir: &str, folder: &str) -> String {
    if folder.is_empty() || folder == "." {
        return output_dir.to_owned();
    }
    if output_dir.is_empty() {
        return folder.to_owned();
    }
    std::path::Path::new(output_dir)
        .join(folder)
        .to_string_lossy()
        .into_owned()
}

/// Target folder normalized for cross-job comparison: absolute, with `.` and
/// `..` folded and case folded on Windows/macOS (their default filesystems are
/// case-insensitive). Windows additionally folds separators and trailing
/// dots/spaces the way the OS resolves paths.
fn target_key(output_dir: &str, folder: &str) -> String {
    let joined = if folder.is_empty() || folder == "." {
        if output_dir.is_empty() {
            "."
        } else {
            output_dir
        }
    } else {
        return target_key_raw(&content_dir(output_dir, folder));
    };
    target_key_raw(joined)
}

fn target_key_raw(raw: &str) -> String {
    let path = std::path::Path::new(raw);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = std::path::PathBuf::new();
    for component in absolute.components() {
        use std::path::Component;
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => {
                #[cfg(windows)]
                let cleaned = part
                    .to_string_lossy()
                    .trim_end_matches(['.', ' '])
                    .to_owned();
                #[cfg(not(windows))]
                let cleaned = part.to_string_lossy().into_owned();
                out.push(cleaned);
            }
            other => out.push(other.as_os_str()),
        }
    }
    #[cfg(windows)]
    let key = out.to_string_lossy().replace('/', "\\").to_lowercase();
    #[cfg(target_os = "macos")]
    let key = out.to_string_lossy().to_lowercase();
    #[cfg(all(unix, not(target_os = "macos")))]
    let key = out.to_string_lossy().into_owned();
    key
}

struct Destination {
    dir: String,
    flat: bool,
    files: Option<Vec<String>>,
}

fn destination_for(
    output_dir: &str,
    folder: &str,
    layout: crate::store::ContentLayout,
    files: Option<&[ListedFile]>,
) -> Destination {
    let flat = is_flat_layout(layout, folder, files.map(|list| list.len()));
    let dir = target_key(output_dir, folder);
    let files = if flat {
        files.map(|list| {
            let root = content_dir(output_dir, folder);
            list.iter()
                .map(|file| {
                    let joined = if root.is_empty() {
                        std::path::PathBuf::from(&file.path)
                    } else {
                        std::path::Path::new(&root).join(&file.path)
                    };
                    target_key_raw(&joined.to_string_lossy())
                })
                .collect()
        })
    } else {
        None
    };
    Destination { dir, flat, files }
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let a = std::path::Path::new(a);
    let b = std::path::Path::new(b);
    a.starts_with(b) || b.starts_with(a)
}

fn destinations_collide(a: &Destination, b: &Destination) -> bool {
    match (a.flat, b.flat) {
        (true, true) => match (&a.files, &b.files) {
            (Some(left), Some(right)) => left
                .iter()
                .any(|x| right.iter().any(|y| paths_overlap(x, y))),
            // Unknown flat file lists cannot prove a collision: distinct
            // flat jobs mostly hold different files in the same save root.
            // Admission re-checks fresh jobs once metadata lists the files.
            _ => false,
        },
        (true, false) => match &a.files {
            Some(list) => list.iter().any(|path| paths_overlap(path, &b.dir)),
            None => false,
        },
        (false, true) => match &b.files {
            Some(list) => list.iter().any(|path| paths_overlap(&a.dir, path)),
            None => false,
        },
        (false, false) => paths_overlap(&a.dir, &b.dir),
    }
}

/// Folder name for one torrent inside the save folder: the torrent name
/// reduced to a single safe path component.
pub fn data_folder_name(name: &str, infohash: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let mut cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if cleaned.chars().count() > 120 {
        cleaned = cleaned.chars().take(120).collect();
        cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    }
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || reserved {
        cleaned = format!("_{}", infohash.chars().take(12).collect::<String>());
    }
    cleaned
}

/// Wasted bytes for display: hidden while `Active`, because fetched bytes
/// include in-flight chunks and read nonzero mid-download. Returns `None`
/// ("—") for actively downloading jobs.
pub fn display_wasted(state: JobState, wasted_bytes: u64) -> Option<u64> {
    if state == JobState::Active {
        None
    } else {
        Some(wasted_bytes)
    }
}

/// qBittorrent-style popularity: share ratio per month of time active.
/// Returns `None` (shown as "—") until a minute of activity; months are
/// 30-day months, matching qB.
pub fn popularity(ratio: f32, active_secs: u64) -> Option<f32> {
    if active_secs < 60 {
        return None;
    }
    Some(ratio / (active_secs as f32 / 2_592_000.0))
}

/// Downsample a have-bitfield to `buckets` cells for the pieces bar: each
/// cell is the fraction of owned pieces in its span (1.0 full, 0.0 missing).
/// Empty input or zero buckets give an empty bar; more buckets than pieces
/// pads the tail with empty cells instead of duplicating pieces.
pub fn downsample_pieces(have: &[bool], buckets: usize) -> Vec<f32> {
    if have.is_empty() || buckets == 0 {
        return Vec::new();
    }
    if buckets >= have.len() {
        let mut out: Vec<f32> = have.iter().map(|b| f32::from(*b)).collect();
        out.resize(buckets, 0.0);
        return out;
    }
    let n = have.len();
    (0..buckets)
        .map(|i| {
            let start = i * n / buckets;
            let end = ((i + 1) * n / buckets).max(start + 1).min(n);
            let total = end - start;
            if total == 0 {
                return 0.0;
            }
            have[start..end].iter().filter(|b| **b).count() as f32 / total as f32
        })
        .collect()
}

/// Short duration for Time Active / Seeded For: "12s", "7m 03s", "5h 12m",
/// "3d 4h".
pub fn format_duration_secs(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600)
    } else if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

pub trait Backend {
    type Handle: Clone;
    /// Options collected for the next add/restore of this infohash.
    fn configure_add(&mut self, _infohash: &str, _spec: &AddSpec) {}
    /// Live speed caps in KiB/s; 0 means unlimited.
    fn apply_caps(&self, _down_kbps: u32, _up_kbps: u32) {}
    /// Per-add tracker overrides for newly added torrents (disable flag plus
    /// forced re-announce interval in seconds, 0 = default). Default ignores
    /// it so existing backends keep compiling; PeerSession honours it.
    fn set_tracker_add_options(&self, _disable: bool, _interval_secs: u64) {}
    fn add_torrent(&mut self, infohash: &str) -> Result<Self::Handle, EngineError>;
    fn restore_torrent(
        &mut self,
        infohash: &str,
        resume: &[u8],
    ) -> Result<Self::Handle, EngineError>;
    fn pause_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError>;
    fn resume_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError>;
    fn remove_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError>;
    fn set_peer_limit(&mut self, handle: &Self::Handle, limit: u32);
    /// Per-torrent speed caps in KiB/s (0 = unlimited). Returns false when
    /// the torrent cannot take them yet, so the caller retries later.
    fn set_torrent_limits(
        &mut self,
        _handle: &Self::Handle,
        _down_kbps: u32,
        _up_kbps: u32,
    ) -> bool {
        true
    }
    fn set_output_dir(&mut self, infohash: &str, dir: String);
    fn source_data(&self, infohash: &str) -> Option<Vec<u8>>;
    fn file_list(&self, handle: &Self::Handle) -> Option<Vec<ListedFile>>;
    /// One-shot overwrite flag for the next add of this infohash (imports
    /// reuse existing files and hash-check them). Default ignores it so
    /// existing backends keep compiling; PeerSession honours it.
    fn set_import_overwrite(&mut self, _infohash: &str, _overwrite: bool) {}
    /// Torrent metadata fetched for a magnet job but not yet admitted.
    fn resolved_torrent_bytes(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }
    fn current_only(&self, handle: &Self::Handle) -> Option<Vec<usize>>;
    fn set_only_files(&mut self, handle: &Self::Handle, only: &HashSet<usize>);
    fn current_priorities(&self, handle: &Self::Handle) -> Option<Vec<usize>>;
    fn set_file_priorities(&mut self, handle: &Self::Handle, order: &[usize]);
    // File list for a magnet link WITHOUT adding a job (metadata fetch only).
    fn resolve_files(&self, link: &str) -> Result<Vec<ListedFile>, EngineError>;
    fn peer_rows(&self, handle: &Self::Handle) -> Vec<PeerRow>;
    fn tracker_rows(&self, _handle: &Self::Handle, _infohash: &str) -> Vec<TrackerRow> {
        Vec::new()
    }
    /// Have-bitfield for the pieces bar; `None` while metadata is unresolved.
    /// Default ignores it so existing backends keep compiling.
    fn have_pieces(&self, _handle: &Self::Handle) -> Option<PieceBitfield> {
        None
    }
    /// Comment-style metadata; `None` when the backend cannot provide it.
    fn torrent_meta(&self, _handle: &Self::Handle) -> Option<TorrentMeta> {
        None
    }
    /// Global speed caps in KiB/s; 0 means unlimited.
    fn speed_caps_kbps(&self) -> (u32, u32) {
        (0, 0)
    }
    fn file_progress(&self, handle: &Self::Handle) -> Vec<u64>;
    fn session_uploaded(&self, handle: &Self::Handle) -> u64;
    /// True while the backend hash-checks existing data (librqbit's
    /// initializing state): the job shows "Checking" with check progress.
    fn is_checking(&self, _handle: &Self::Handle) -> bool {
        false
    }
    fn stats(&self, handle: &Self::Handle) -> TorrentStats;
    fn resume_data(&self, handle: &Self::Handle) -> Vec<u8>;
}

/// Backends that can remember `.torrent` bytes for a later add (imports add
/// through the engine, but the bytes live in the backend like other sources).
pub trait RememberSource {
    fn remember_torrent_bytes(&self, infohash: &str, bytes: Vec<u8>);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeFile {
    name: String,
    backend: Option<serde_json::Value>,
    #[serde(default)]
    output_dir: Option<String>,
    // Per-torrent folder override (e.g. "." for flat qB layouts). Older
    // resume files lack it and fall back to `data_folder_name`.
    #[serde(default)]
    folder: Option<String>,
    // Same: older files lack it and infer from `folder` ("." or "" was
    // always the flat/no-subfolder add, anything else a subfolder add).
    #[serde(default)]
    layout: Option<crate::store::ContentLayout>,
    #[serde(default)]
    uploaded_total: u64,
    #[serde(default)]
    added_at: u64,
    // When the job first reached Done; absent in older resume files.
    // `done_at` is the old name for the same field, still accepted on load.
    #[serde(default, alias = "done_at")]
    completed_at: Option<u64>,
    /// Cumulative payload bytes downloaded (speed-integrated per tick).
    #[serde(default)]
    downloaded_total: u64,
    /// Seconds admitted with a backend handle.
    #[serde(default)]
    active_secs: u64,
    /// Seconds spent in `Done`; the seed-time goal counts from this.
    #[serde(default)]
    seeded_secs: u64,
    /// Paused jobs come back paused after a restart.
    #[serde(default)]
    paused: bool,
    /// Selected file indexes (None = all files).
    #[serde(default)]
    only_files: Option<Vec<usize>>,
    /// Download priority order (None = default order).
    #[serde(default)]
    file_priorities: Option<Vec<usize>>,
    /// Per-torrent speed/ratio overrides.
    #[serde(default)]
    limits: Option<TorrentLimits>,
    /// Force-started jobs ignore the active-download limit.
    #[serde(default)]
    forced: bool,
}

impl ResumeFile {
    fn layout_resolved(&self) -> crate::store::ContentLayout {
        use crate::store::ContentLayout;
        self.layout.unwrap_or(match self.folder.as_deref() {
            Some(".") | Some("") => ContentLayout::NoSubfolder,
            _ => ContentLayout::Subfolder,
        })
    }
}

struct JobEntry<H> {
    name: String,
    output_dir: String,
    /// Per-torrent folder inside `output_dir` that holds this job's data.
    folder: String,
    layout: crate::store::ContentLayout,
    /// Import adds pass overwrite so existing files are reused and checked.
    overwrite: bool,
    /// Loaded from a saved resume; keeps its stored destination instead of
    /// running the add-time collision guard again.
    restored: bool,
    state: JobState,
    error: Option<String>,
    handle: Option<H>,
    stats: TorrentStats,
    uploaded_total: u64,
    last_uploaded: u64,
    /// Raw bytes fetched from peers, accumulated across handle resets.
    fetched_total: u64,
    last_fetched: u64,
    added_at: u64,
    /// Seconds admitted with a backend handle (Time Active).
    active_secs: u64,
    /// Seconds spent in `Done` (Seeded For).
    seeded_secs: u64,
    /// Payload bytes downloaded, this session and across sessions.
    downloaded_session: u64,
    downloaded_total: u64,
    /// Unix time the job finished, if it has.
    completed_at: Option<u64>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct Engine<B: Backend> {
    backend: B,
    store: Store,
    caps: EngineCaps,
    jobs: HashMap<String, JobEntry<B::Handle>>,
    pending_only: HashMap<String, HashSet<usize>>,
    pending_priorities: HashMap<String, Vec<usize>>,
    order: Vec<String>,
    share_ratio: f32,
    seed_time_secs: u64,
    /// When a seeding goal is met: remove the job (false pauses it).
    seed_remove: bool,
    last_tick: Option<Instant>,
    /// Per-torrent overrides; absent means all-global.
    limits: HashMap<String, TorrentLimits>,
    /// Jobs started with "force start": they bypass the queue limit and do
    /// not use up one of its slots.
    forced: HashSet<String>,
    /// Plain-language reason new downloads are held (low disk space).
    /// `None` when admission is open.
    disk_block: Option<String>,
    /// Jobs that reached Done since the last `take_completions`.
    completions: Vec<CompletedJob>,
    /// Jobs whose files are being relocated; they stay out of admission.
    moving: HashSet<String>,
    /// Per-torrent caps last pushed to the backend (KiB/s), so unchanged
    /// limits are not re-applied every tick.
    applied_limits: HashMap<String, (u32, u32)>,
}

/// A download that just finished, for post-completion actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedJob {
    pub id: String,
    pub name: String,
    pub size_bytes: u64,
    /// Folder holding the job's content right now.
    pub dir: String,
}

/// Snapshot for verification and safe relocation (PT-11 / PT-12).
#[derive(Debug, Clone)]
pub struct JobLocation {
    pub id: String,
    pub output_dir: String,
    pub folder: String,
    pub layout: crate::store::ContentLayout,
    pub content_dir: std::path::PathBuf,
    pub bytes: Option<Vec<u8>>,
    pub selected: Option<HashSet<usize>>,
    pub files: Vec<String>,
}

/// Snapshot for Force recheck verification outside the engine lock.
#[derive(Debug, Clone)]
pub struct RecheckContext {
    pub id: String,
    pub bytes: Vec<u8>,
    pub content_dir: std::path::PathBuf,
    pub selected: Option<HashSet<usize>>,
    pub priorities: Option<Vec<usize>>,
    pub was_paused: bool,
}

/// What a relocation needs from the caller: move `files` (relative paths)
/// from `old_base` to `new_base` with no engine lock held, then report back
/// through `relocate_finish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelocatePlan {
    pub id: String,
    pub old_base: std::path::PathBuf,
    pub new_base: std::path::PathBuf,
    pub files: Vec<String>,
    pub new_output_dir: String,
    /// The job was paused before the move and must stay paused after it.
    pub was_paused: bool,
}

// Gaps past this are treated as sleep/resume and not counted as active time.
const MAX_TICK_GAP_SECS: u64 = 10;

impl<B: Backend> Engine<B> {
    pub fn new(backend: B, store: Store, caps: EngineCaps) -> Self {
        Self {
            backend,
            store,
            caps: caps.clamped(),
            jobs: HashMap::new(),
            pending_only: HashMap::new(),
            pending_priorities: HashMap::new(),
            order: Vec::new(),
            share_ratio: 0.0,
            seed_time_secs: 0,
            seed_remove: false,
            last_tick: None,
            limits: HashMap::new(),
            forced: HashSet::new(),
            disk_block: None,
            completions: Vec::new(),
            moving: HashSet::new(),
            applied_limits: HashMap::new(),
        }
    }

    /// Live connection caps. Raising `max_active` admits waiting jobs.
    pub fn set_caps(&mut self, caps: EngineCaps) {
        self.caps = caps.clamped();
        self.rebalance();
        self.admit();
    }

    /// Seed-to-ratio goal; 0 disables. Read by `tick` (slice 3 Task 2).
    pub fn set_share_ratio(&mut self, ratio: f32) {
        self.share_ratio = ratio;
    }

    /// Seeding goals: ratio (0 disables), time in seconds (0 disables), and
    /// what happens when either is met (remove, or pause when false).
    pub fn set_seeding(&mut self, ratio: f32, time_secs: u64, remove: bool) {
        self.share_ratio = ratio;
        self.seed_time_secs = time_secs;
        self.seed_remove = remove;
    }

    pub fn share_ratio(&self) -> f32 {
        self.share_ratio
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    fn active_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|(id, j)| j.state == JobState::Active && !self.forced.contains(*id))
            .count()
    }

    fn resume_for(&self, id: &str) -> Result<Option<ResumeFile>, EngineError> {
        match self.store.load_resume(id) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| EngineError::BadResume(id.to_owned())),
            Err(StoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(EngineError::Store(e)),
        }
    }

    /// File list from remembered or resolved torrent bytes, without needing
    /// a backend handle. Magnets without metadata yet return `None`.
    fn incoming_files(&self, id: &str) -> Option<Vec<ListedFile>> {
        let mut bytes = match self.backend.source_data(id) {
            Some(raw) => match crate::peersession::decode_source(&raw) {
                Ok(crate::peersession::Source::TorrentBytes { bytes }) => Some(bytes),
                _ => None,
            },
            None => None,
        };
        if bytes.is_none() {
            bytes = self.backend.resolved_torrent_bytes(id);
        }
        let bytes = bytes?;
        crate::peersession::list_files_from_bytes(&bytes).ok()
    }

    fn listed_files_for(&self, id: &str, job: &JobEntry<B::Handle>) -> Option<Vec<ListedFile>> {
        if let Some(handle) = job.handle.as_ref() {
            if let Some(files) = self.backend.file_list(handle) {
                return Some(files);
            }
        }
        self.incoming_files(id)
    }

    fn effective_output_dir(&self, output_dir: &str) -> String {
        if !output_dir.is_empty() {
            return output_dir.to_owned();
        }
        self.store
            .load_settings()
            .map(|settings| settings.save_path)
            .unwrap_or_default()
    }

    fn choose_destination(
        &self,
        id: &str,
        name: &str,
        output_dir: &str,
        folder: &str,
        layout: crate::store::ContentLayout,
        files: Option<&[ListedFile]>,
    ) -> (String, crate::store::ContentLayout) {
        let output_dir = self.effective_output_dir(output_dir);
        let existing: Vec<Destination> = self
            .jobs
            .iter()
            .filter(|(other, _)| other.as_str() != id)
            .map(|(other, job)| {
                let held = self.listed_files_for(other, job);
                destination_for(
                    &self.effective_output_dir(&job.output_dir),
                    &job.folder,
                    job.layout,
                    held.as_deref(),
                )
            })
            .collect();
        let was_flat = is_flat_layout(layout, folder, files.map(|list| list.len()));
        let current = destination_for(&output_dir, folder, layout, files);
        if !existing
            .iter()
            .any(|held| destinations_collide(&current, held))
        {
            return (folder.to_owned(), layout);
        }
        // Moving a flat job into a folder changes its layout; otherwise keep
        // the user's layout choice and only suffix the folder name.
        let moved_layout = if was_flat {
            crate::store::ContentLayout::Subfolder
        } else {
            layout
        };
        let base = if folder.is_empty() || folder == "." {
            data_folder_name(name, id)
        } else {
            folder.to_owned()
        };
        let short: String = id.chars().take(8).collect();
        for attempt in 0..1000 {
            let candidate = if attempt == 0 {
                format!("{base} [{short}]")
            } else {
                format!("{base} [{short}-{}]", attempt + 1)
            };
            let dest = destination_for(&output_dir, &candidate, moved_layout, files);
            if !existing
                .iter()
                .any(|held| destinations_collide(&dest, held))
            {
                return (candidate, moved_layout);
            }
        }
        (format!("{base} [{id}]"), moved_layout)
    }

    fn admit_one(&mut self, id: &str, cached: Option<ResumeFile>) -> Result<(), EngineError> {
        if let Some(handle) = self.jobs.get(id).and_then(|j| j.handle.clone()) {
            self.backend.resume_torrent(&handle)?;
            let job = self.jobs.get_mut(id).expect("checked above");
            job.state = JobState::Active;
            job.error = None;
            return Ok(());
        }
        let resume = match cached {
            Some(r) => Some(r),
            None => self.resume_for(id)?,
        };
        // Resolve the real destination right before opening. Magnets gain
        // their file list here, and fresh jobs may collide with jobs added
        // earlier. Restored jobs keep the destination saved in their resume:
        // renaming them at startup would point the backend at an empty
        // folder and redownload data already on disk.
        if let Some(job) = self.jobs.get(id).filter(|job| !job.overwrite) {
            let name = job.name.clone();
            let output_dir = job.output_dir.clone();
            let mut folder = job.folder.clone();
            let layout = job.layout;
            let restored = job.restored;
            let files = self.listed_files_for(id, job);
            if layout == crate::store::ContentLayout::Original
                && folder.is_empty()
                && files.as_ref().is_some_and(|list| list.len() > 1)
            {
                folder = data_folder_name(&name, id);
            }
            let (folder, layout) = if restored {
                (folder, layout)
            } else {
                self.choose_destination(id, &name, &output_dir, &folder, layout, files.as_deref())
            };
            if let Some(job) = self.jobs.get_mut(id) {
                job.folder = folder;
                job.layout = layout;
            }
        }
        if let Some(dir) = resume.as_ref().and_then(|r| r.output_dir.clone()) {
            if !dir.is_empty() {
                self.backend.set_output_dir(id, dir);
            }
        }
        let spec = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            let only_files = self.pending_only.get(id).map(|set| {
                let mut v: Vec<usize> = set.iter().copied().collect();
                v.sort_unstable();
                v
            });
            AddSpec {
                output_dir: job.output_dir.clone(),
                folder: job.folder.clone(),
                only_files,
                file_priorities: self.pending_priorities.get(id).cloned(),
            }
        };
        self.backend.configure_add(id, &spec);
        let overwrite = self.jobs.get(id).map(|job| job.overwrite).unwrap_or(false);
        self.backend.set_import_overwrite(id, overwrite);
        let handle = match &resume {
            Some(file) => match &file.backend {
                Some(value) => {
                    let bytes = serde_json::to_vec(value)?;
                    self.backend.restore_torrent(id, &bytes)?
                }
                None => self.backend.add_torrent(id)?,
            },
            None => self.backend.add_torrent(id)?,
        };
        if let Some(job) = self.jobs.get_mut(id) {
            job.handle = Some(handle.clone());
            job.state = JobState::Active;
            job.error = None;
        }
        if let Some(only) = self.pending_only.remove(id) {
            if let Some(handle) = self.jobs.get(id).and_then(|j| j.handle.clone()) {
                self.backend.set_only_files(&handle, &only);
            }
        }
        if let Some(order) = self.pending_priorities.remove(id) {
            if let Some(handle) = self.jobs.get(id).and_then(|j| j.handle.clone()) {
                self.backend.set_file_priorities(&handle, &order);
            }
        }
        Ok(())
    }

    fn admit(&mut self) {
        // Jobs whose metadata is not ready stay queued and are skipped for
        // the rest of this pass so other queued jobs can still start.
        let mut waiting: HashSet<String> = HashSet::new();
        // Forced jobs bypass both the queue limit and the disk guard: the
        // user asked for them explicitly.
        let forced: Vec<String> = self
            .order
            .iter()
            .filter(|id| {
                self.forced.contains(*id)
                    && self
                        .jobs
                        .get(*id)
                        .is_some_and(|j| j.state == JobState::Queued)
            })
            .cloned()
            .collect();
        for id in forced {
            match self.admit_one(&id, None) {
                Ok(()) => {}
                Err(EngineError::NotReady(_)) => {}
                Err(e) => {
                    if let Some(job) = self.jobs.get_mut(&id) {
                        job.state = JobState::Error;
                        job.error = Some(e.to_string());
                    }
                }
            }
        }
        if self.disk_block.is_some() {
            self.rebalance();
            return;
        }
        while self.active_count() < self.caps.max_active as usize {
            let next = self
                .order
                .iter()
                .find(|id| {
                    !waiting.contains(*id)
                        && !self.forced.contains(*id)
                        && self
                            .jobs
                            .get(*id)
                            .is_some_and(|j| j.state == JobState::Queued)
                })
                .cloned();
            match next {
                Some(id) => match self.admit_one(&id, None) {
                    Ok(()) => {}
                    Err(EngineError::NotReady(_)) => {
                        waiting.insert(id);
                    }
                    Err(e) => {
                        log::error!("engine: cannot admit job {id}: {e}");
                        if let Some(job) = self.jobs.get_mut(&id) {
                            job.state = JobState::Error;
                            job.error = Some(e.to_string());
                        }
                    }
                },
                None => break,
            }
        }
        self.rebalance();
    }

    fn rebalance(&mut self) {
        let mut active = Vec::new();
        let mut done = Vec::new();
        for id in &self.order {
            let Some(job) = self.jobs.get(id) else {
                continue;
            };
            if job.handle.is_none() {
                continue;
            }
            match job.state {
                JobState::Active => active.push(id.clone()),
                JobState::Done => done.push(id.clone()),
                _ => {}
            }
        }
        let peers: Vec<String> = active.into_iter().chain(done).collect();
        let n = peers.len() as u32;
        if n == 0 {
            return;
        }
        // Distribute the total permit budget across every peer-bearing handle
        // (downloaders first, then seeders). With fewer permits than jobs the
        // tail gets 0, not an over-budget 1.
        let share = (self.caps.total / n).min(self.caps.per_torrent);
        let mut limits = vec![share; peers.len()];
        let mut left = self.caps.total.saturating_sub(share.saturating_mul(n));
        while left > 0 {
            let mut progressed = false;
            for limit in &mut limits {
                if left == 0 {
                    break;
                }
                if *limit < self.caps.per_torrent {
                    *limit += 1;
                    left -= 1;
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        for (id, limit) in peers.iter().zip(limits) {
            if let Some(handle) = self.jobs.get(id).and_then(|j| j.handle.clone()) {
                self.backend.set_peer_limit(&handle, limit);
            }
        }
    }

    pub fn add(
        &mut self,
        infohash: String,
        name: String,
        output_dir: String,
    ) -> Result<(), EngineError> {
        self.add_with_options(infohash, name, output_dir, AddOptions::default())
    }

    /// Add a job with its start options. Paused adds stay `Paused` without
    /// touching the backend; file selection and priorities reach the backend
    /// through `AddSpec` on admission, so deselected files are never fetched.
    pub fn add_with_options(
        &mut self,
        infohash: String,
        name: String,
        output_dir: String,
        opts: AddOptions,
    ) -> Result<(), EngineError> {
        if self.jobs.contains_key(&infohash) {
            return Err(EngineError::Duplicate(infohash));
        }
        if !output_dir.is_empty() {
            self.backend.set_output_dir(&infohash, output_dir.clone());
        }
        if let Some(only) = opts.only_files {
            self.pending_only.insert(infohash.clone(), only);
        }
        if let Some(order) = opts.priorities {
            self.pending_priorities.insert(infohash.clone(), order);
        }
        let files = self.incoming_files(&infohash);
        let folder = if opts.layout == crate::store::ContentLayout::Original {
            match files.as_ref() {
                Some(list) if list.len() > 1 => data_folder_name(&name, &infohash),
                _ => String::new(),
            }
        } else {
            folder_for_layout(opts.layout, &name, &infohash)
        };
        let (folder, layout) = self.choose_destination(
            &infohash,
            &name,
            &output_dir,
            &folder,
            opts.layout,
            files.as_deref(),
        );
        let state = if opts.paused {
            JobState::Paused
        } else {
            JobState::Queued
        };
        self.order.push(infohash.clone());
        self.jobs.insert(
            infohash,
            JobEntry {
                name,
                output_dir,
                folder,
                layout,
                overwrite: false,
                restored: false,
                state,
                error: None,
                handle: None,
                stats: TorrentStats::default(),
                uploaded_total: 0,
                last_uploaded: 0,
                fetched_total: 0,
                last_fetched: 0,
                active_secs: 0,
                seeded_secs: 0,
                downloaded_session: 0,
                downloaded_total: 0,
                completed_at: None,
                added_at: now_unix(),
            },
        );
        if !opts.paused {
            self.admit();
        }
        Ok(())
    }

    /// Import add: `folder` overrides the engine default (`None` means
    /// `data_folder_name`, `Some(".")` puts flat content directly under
    /// `output_dir`); `overwrite` reuses existing files with a hash check.
    /// Paused imports keep the overwrite flag in the job so it still applies
    /// when the job is resumed and admitted later.
    pub fn add_import(
        &mut self,
        infohash: String,
        name: String,
        output_dir: String,
        folder: Option<String>,
        overwrite: bool,
        paused: bool,
    ) -> Result<(), EngineError> {
        if self.jobs.contains_key(&infohash) {
            return Err(EngineError::Duplicate(infohash));
        }
        if !output_dir.is_empty() {
            self.backend.set_output_dir(&infohash, output_dir.clone());
        }
        let layout = match folder.as_deref() {
            Some(".") | Some("") => crate::store::ContentLayout::NoSubfolder,
            _ => crate::store::ContentLayout::Subfolder,
        };
        // Layout and folder stay consistent: a flat import has no folder
        // ("."), so deletion picks files instead of removing a wrong dir.
        let folder = match layout {
            crate::store::ContentLayout::NoSubfolder => ".".to_owned(),
            _ => folder
                .filter(|f| !f.is_empty())
                .unwrap_or_else(|| data_folder_name(&name, &infohash)),
        };
        let state = if paused {
            JobState::Paused
        } else {
            JobState::Queued
        };
        self.order.push(infohash.clone());
        self.jobs.insert(
            infohash,
            JobEntry {
                name,
                output_dir,
                folder,
                layout,
                overwrite,
                restored: false,
                state,
                error: None,
                handle: None,
                stats: TorrentStats::default(),
                uploaded_total: 0,
                last_uploaded: 0,
                fetched_total: 0,
                last_fetched: 0,
                active_secs: 0,
                seeded_secs: 0,
                downloaded_session: 0,
                downloaded_total: 0,
                completed_at: None,
                added_at: now_unix(),
            },
        );
        if !paused {
            self.admit();
        }
        Ok(())
    }

    /// Queued jobs that have no backend handle yet, with their source bytes.
    /// Lets the UI fetch magnet metadata off the lock so admission does not wait.
    pub fn queued_sources(&self) -> Vec<(String, Vec<u8>)> {
        self.order
            .iter()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                if job.state != JobState::Queued || job.handle.is_some() {
                    return None;
                }
                Some((id.clone(), self.backend.source_data(id)?))
            })
            .collect()
    }

    fn save_job_resume(&self, id: &str, job: &JobEntry<B::Handle>) -> Result<(), EngineError> {
        let raw = match &job.handle {
            Some(handle) => Some(self.backend.resume_data(handle)),
            None => self.backend.source_data(id),
        };
        let Some(raw) = raw else {
            return Ok(());
        };
        let backend = Some(serde_json::from_slice(&raw)?);
        let only_files = match self.pending_only.get(id) {
            Some(set) => {
                let mut v: Vec<usize> = set.iter().copied().collect();
                v.sort_unstable();
                Some(v)
            }
            None => job
                .handle
                .as_ref()
                .and_then(|h| self.backend.current_only(h)),
        };
        let file_priorities = self.pending_priorities.get(id).cloned().or_else(|| {
            job.handle
                .as_ref()
                .and_then(|h| self.backend.current_priorities(h))
        });
        let file = ResumeFile {
            name: job.name.clone(),
            output_dir: if job.output_dir.is_empty() {
                None
            } else {
                Some(job.output_dir.clone())
            },
            folder: Some(job.folder.clone()),
            layout: Some(job.layout),
            uploaded_total: job.uploaded_total,
            added_at: job.added_at,
            completed_at: job.completed_at,
            downloaded_total: job.downloaded_total,
            active_secs: job.active_secs,
            seeded_secs: job.seeded_secs,
            paused: job.state == JobState::Paused,
            only_files,
            file_priorities,
            limits: self.limits.get(id).copied().filter(|l| !l.is_default()),
            forced: self.forced.contains(id),
            backend,
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        self.store.save_resume(id, &bytes)?;
        Ok(())
    }

    pub fn pause(&mut self, id: &str) -> Result<(), EngineError> {
        self.forced.remove(id);
        let (state, handle) = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            (job.state, job.handle.clone())
        };
        match state {
            JobState::Active => {
                // Capture resume data while the handle is still live, then
                // persist the paused flag so a crash keeps the job paused.
                if let Some(job) = self.jobs.get(id) {
                    self.save_job_resume(id, job)?;
                }
                if let Some(handle) = &handle {
                    self.backend.pause_torrent(handle)?;
                }
                self.jobs.get_mut(id).expect("checked above").state = JobState::Paused;
                if let Some(job) = self.jobs.get(id) {
                    self.save_job_resume(id, job)?;
                }
                self.admit();
                Ok(())
            }
            JobState::Queued => {
                self.jobs.get_mut(id).expect("checked above").state = JobState::Paused;
                if let Some(job) = self.jobs.get(id) {
                    self.save_job_resume(id, job)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn resume(&mut self, id: &str) -> Result<(), EngineError> {
        if !self.jobs.contains_key(id) {
            return Err(EngineError::UnknownId(id.to_owned()));
        }
        // Files are being moved: the relocation re-admits the job itself.
        if self.moving.contains(id) {
            return Ok(());
        }
        if self
            .jobs
            .get(id)
            .is_some_and(|j| matches!(j.state, JobState::Paused | JobState::Error))
        {
            // Keep queue position: state flips in place, no push-to-end.
            // Error jobs retry the same way: clear the error and re-admit.
            let job = self.jobs.get_mut(id).expect("checked above");
            job.state = JobState::Queued;
            job.error = None;
            if let Some(job) = self.jobs.get(id) {
                self.save_job_resume(id, job)?;
            }
            self.admit();
        }
        Ok(())
    }

    /// Per-torrent overrides for `id` (all zero when none are set).
    pub fn torrent_limits(&self, id: &str) -> TorrentLimits {
        self.limits.get(id).copied().unwrap_or_default()
    }

    /// Set per-torrent speed caps (KiB/s) and ratio goal; zero clears a
    /// field. Speed caps reach the backend through `apply_torrent_limits`
    /// (the worker calls it every tick), so they take effect live.
    pub fn set_torrent_limits(
        &mut self,
        id: &str,
        limits: TorrentLimits,
    ) -> Result<(), EngineError> {
        if !self.jobs.contains_key(id) {
            return Err(EngineError::UnknownId(id.to_owned()));
        }
        if limits.is_default() {
            self.limits.remove(id);
        } else {
            self.limits.insert(id.to_owned(), limits);
        }
        if let Some(job) = self.jobs.get(id) {
            if job.handle.is_some() {
                self.save_job_resume(id, job)?;
            }
        }
        Ok(())
    }

    /// Start a job now, ignoring the queue limit and the disk guard. The
    /// job does not use up a queue slot, and pausing it returns it to the
    /// normal queue.
    pub fn force_start(&mut self, id: &str) -> Result<(), EngineError> {
        let state = self
            .jobs
            .get(id)
            .map(|j| j.state)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        match state {
            JobState::Queued | JobState::Paused | JobState::Error => {
                self.forced.insert(id.to_owned());
                if let Some(job) = self.jobs.get_mut(id) {
                    job.state = JobState::Queued;
                    job.error = None;
                }
                self.admit();
            }
            JobState::Active => {
                // Already running: just stop it counting against the limit.
                self.forced.insert(id.to_owned());
                self.admit();
            }
            _ => {}
        }
        Ok(())
    }

    pub fn is_forced(&self, id: &str) -> bool {
        self.forced.contains(id)
    }

    /// Hold new downloads with a plain-language reason (low disk space), or
    /// release them with `None`. Running non-forced downloads go back to
    /// the queue (paused in the backend) and resume once released.
    pub fn set_disk_block(&mut self, reason: Option<String>) {
        let blocking = reason.is_some();
        self.disk_block = reason;
        if blocking {
            let ids: Vec<String> = self
                .order
                .iter()
                .filter(|id| {
                    !self.forced.contains(*id)
                        && self
                            .jobs
                            .get(*id)
                            .is_some_and(|j| j.state == JobState::Active && j.handle.is_some())
                })
                .cloned()
                .collect();
            for id in ids {
                let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
                if let Some(handle) = handle {
                    if self.backend.pause_torrent(&handle).is_ok() {
                        if let Some(job) = self.jobs.get_mut(&id) {
                            job.state = JobState::Queued;
                        }
                    }
                }
            }
        } else {
            self.admit();
        }
    }

    pub fn disk_block(&self) -> Option<&str> {
        self.disk_block.as_deref()
    }

    /// Put a queued job without a backend handle into `Error` with a message.
    /// The user can retry it with `resume`, and admission is not affected.
    pub fn mark_error(&mut self, id: &str, message: String) {
        if let Some(job) = self.jobs.get_mut(id) {
            if job.state == JobState::Queued && job.handle.is_none() {
                job.state = JobState::Error;
                job.error = Some(message);
            }
        }
    }

    fn move_job(&mut self, id: &str, delta: i32) -> Result<(), EngineError> {
        let pos = self
            .order
            .iter()
            .position(|other| other == id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let len = self.order.len();
        let target = pos
            .saturating_add_signed(delta as isize)
            .min(len.saturating_sub(1));
        if target != pos {
            self.order.swap(pos, target);
        }
        Ok(())
    }

    pub fn move_up(&mut self, id: &str) -> Result<(), EngineError> {
        self.move_job(id, -1)
    }

    pub fn move_down(&mut self, id: &str) -> Result<(), EngineError> {
        self.move_job(id, 1)
    }

    pub fn file_list(&self, id: &str) -> Result<Option<Vec<ListedFile>>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        Ok(job
            .handle
            .as_ref()
            .and_then(|handle| self.backend.file_list(handle)))
    }

    pub fn resolve_files(&self, link: &str) -> Result<Vec<ListedFile>, EngineError> {
        self.backend.resolve_files(link)
    }

    pub fn selected_files(&self, id: &str) -> Result<Option<Vec<usize>>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        Ok(job
            .handle
            .as_ref()
            .and_then(|handle| self.backend.current_only(handle)))
    }

    pub fn set_only_files(&mut self, id: &str, only: HashSet<usize>) -> Result<(), EngineError> {
        let handle = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?
            .handle
            .clone();
        if let Some(handle) = handle {
            self.backend.set_only_files(&handle, &only);
        }
        self.pending_only.insert(id.to_owned(), only);
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
        }
        Ok(())
    }

    pub fn peer_rows(&self, id: &str) -> Result<Vec<PeerRow>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        Ok(job
            .handle
            .as_ref()
            .map(|handle| self.backend.peer_rows(handle))
            .unwrap_or_default())
    }

    pub fn file_details(&self, id: &str) -> Result<Vec<FileInfo>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let Some(handle) = job.handle.as_ref() else {
            return Ok(Vec::new());
        };
        let Some(files) = self.backend.file_list(handle) else {
            return Ok(Vec::new());
        };
        let progress = self.backend.file_progress(handle);
        let included: Option<HashSet<usize>> = self.pending_only.get(id).cloned().or_else(|| {
            self.backend
                .current_only(handle)
                .map(|v| v.into_iter().collect())
        });
        Ok(files
            .into_iter()
            .map(|f| {
                let have = progress.get(f.index).copied().unwrap_or(0);
                let p = if f.len == 0 {
                    0.0
                } else {
                    (have as f32 / f.len as f32).min(1.0)
                };
                FileInfo {
                    index: f.index,
                    name: f.path,
                    size: f.len,
                    progress: p,
                    included: included
                        .as_ref()
                        .map(|s| s.contains(&f.index))
                        .unwrap_or(true),
                }
            })
            .collect())
    }

    pub fn details(&self, id: &str) -> Result<JobDetails, EngineError> {
        let files = self.file_details(id)?;
        let (save_dir, content_dir, flat) = {
            let entry = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            (
                entry.output_dir.clone(),
                content_dir(&entry.output_dir, &entry.folder),
                is_flat_layout(entry.layout, &entry.folder, Some(files.len())),
            )
        };
        let job = self
            .jobs()
            .into_iter()
            .find(|j| j.id == id)
            .expect("checked above");
        // uploaded_total is live now: slice 3 Task 2 accumulates it in tick.
        let entry = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let (pieces, meta) = match entry.handle.as_ref() {
            Some(handle) => (
                self.backend.have_pieces(handle),
                self.backend.torrent_meta(handle),
            ),
            None => (None, None),
        };
        let (uploaded_session, seeds, peers_seen) = match entry.handle.as_ref() {
            Some(handle) => (
                self.backend.session_uploaded(handle),
                entry.stats.seeds,
                entry.stats.peers_seen,
            ),
            None => (0, 0, 0),
        };
        let (down_limit_kbps, up_limit_kbps) = self.backend.speed_caps_kbps();
        let trackers = entry
            .handle
            .as_ref()
            .map(|handle| self.backend.tracker_rows(handle, id))
            .unwrap_or_default();
        Ok(JobDetails {
            job,
            peers: self.peer_rows(id)?,
            files,
            save_dir,
            uploaded_total: entry.uploaded_total,
            trackers,
            content_dir,
            flat,
            info_hash: id.to_owned(),
            pieces,
            meta,
            active_secs: entry.active_secs,
            seeded_secs: entry.seeded_secs,
            downloaded_session: entry.downloaded_session,
            downloaded_total: entry.downloaded_total,
            uploaded_session,
            seeds,
            peers_seen,
            completed_at: entry.completed_at,
            down_limit_kbps,
            up_limit_kbps,
            peer_limit: self.caps.per_torrent,
            wasted_bytes: entry.stats.wasted_bytes,
        })
    }

    pub fn set_file_enabled(
        &mut self,
        id: &str,
        index: usize,
        enabled: bool,
    ) -> Result<(), EngineError> {
        let count = self.file_list(id)?.map(|v| v.len()).unwrap_or(0);
        if index >= count {
            return Err(EngineError::Backend(format!("no file at index {index}")));
        }
        let mut set: HashSet<usize> = if let Some(pending) = self.pending_only.get(id) {
            pending.clone()
        } else if let Some(only) = self.selected_files(id)? {
            only.into_iter().collect()
        } else {
            (0..count).collect()
        };
        if enabled {
            set.insert(index);
        } else {
            set.remove(&index);
            if set.is_empty() {
                return Err(EngineError::Backend("cannot exclude every file".to_owned()));
            }
        }
        self.set_only_files(id, set)
    }

    pub fn file_priorities(&self, id: &str) -> Result<Option<Vec<usize>>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        Ok(job
            .handle
            .as_ref()
            .and_then(|handle| self.backend.current_priorities(handle)))
    }

    pub fn set_file_priorities(&mut self, id: &str, order: Vec<usize>) -> Result<(), EngineError> {
        let handle = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?
            .handle
            .clone();
        if let Some(handle) = handle {
            self.backend.set_file_priorities(&handle, &order);
        }
        self.pending_priorities.insert(id.to_owned(), order);
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str, delete_data: bool) -> Result<(), EngineError> {
        // Resolve the data dir BEFORE touching the backend: a settings error
        // here keeps backend and job untouched, so the remove can be retried.
        // Classify first: `NoSubfolder` and single-file `Original` share the
        // save root, so only their own files may be removed. Unknown counts
        // fall back to the folder marker.
        let (folder, output_dir, layout) = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            (job.folder.clone(), job.output_dir.clone(), job.layout)
        };
        let file_count = match layout {
            // Only `Original` needs the count; other layouts classify by
            // folder marker alone, so an unresolvable file list (no handle,
            // no metadata yet) must not fail their removal.
            crate::store::ContentLayout::Original => self.flat_entries(id).map(|v| v.len()).ok(),
            _ => None,
        };
        let flat = is_flat_layout(layout, &folder, file_count);
        let data_base: Option<String> = if delete_data {
            let base = if output_dir.is_empty() {
                let settings = self.store.load_settings()?;
                if settings.save_path.is_empty() {
                    String::new()
                } else {
                    settings.save_path.clone()
                }
            } else {
                output_dir.clone()
            };
            (!base.is_empty()).then_some(base)
        } else {
            None
        };
        // Flat jobs share the save root, so only their own included entries
        // that no other job also claims can be removed; capture that list
        // before the backend handle goes away.
        // A refused folder delete keeps the job: validate before the
        // backend handle goes away, so the remove can be retried.
        if delete_data && !flat && !Self::folder_is_removable(&folder) {
            return Err(EngineError::Backend(format!(
                "refusing to delete unsafe folder: {folder}"
            )));
        }
        let flat_files: Option<Vec<String>> = if delete_data && flat {
            match data_base.as_deref() {
                Some(base) => Some(self.flat_delete_candidates(id, base)?),
                None => Some(Vec::new()),
            }
        } else {
            None
        };
        if let Some(handle) = self.jobs.get(id).and_then(|job| job.handle.clone()) {
            // Hard fail: the torrent may still be live in the backend, and
            // dropping our record would orphan it beyond our control.
            self.backend.remove_torrent(&handle)?;
        }
        // From here the backend copy is gone, so cleanup failures must never
        // strand the job: drop our record and report the problem instead.
        // Otherwise re-adding the same torrent fails as "already in list"
        // while deleting it again fails as "not in db".
        let mut problem: Option<EngineError> = None;
        if let Err(e) = self.store.remove_resume(id) {
            problem = Some(e.into());
        }
        if let Some(base) = data_base.as_deref() {
            let result = if flat {
                match flat_files.as_deref() {
                    Some(files) => Self::safe_remove_flat_files(base, files),
                    None => Ok(()),
                }
            } else {
                Self::safe_remove_dir(base, &folder)
            };
            if let Err(e) = result {
                if problem.is_none() {
                    problem = Some(e);
                }
            }
        }
        self.jobs.remove(id);
        self.limits.remove(id);
        self.forced.remove(id);
        self.order.retain(|other| other != id);
        self.rebalance();
        if let Some(e) = problem {
            return Err(e);
        }
        Ok(())
    }

    /// File names a flat job owns for deletion. Works without an active
    /// handle by reading the remembered `.torrent` bytes. A job whose file
    /// list cannot be determined returns an error instead of claiming success.
    fn flat_entries(&self, id: &str) -> Result<Vec<(String, bool)>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        if let Some(handle) = job.handle.as_ref() {
            let files = self.backend.file_list(handle).ok_or_else(|| {
                EngineError::Backend(format!("cannot determine files for flat job: {id}"))
            })?;
            let included: Option<HashSet<usize>> =
                self.pending_only.get(id).cloned().or_else(|| {
                    self.backend
                        .current_only(handle)
                        .map(|v| v.into_iter().collect())
                });
            return Ok(files
                .into_iter()
                .map(|f| {
                    let inc = included
                        .as_ref()
                        .map(|s| s.contains(&f.index))
                        .unwrap_or(true);
                    (f.path, inc)
                })
                .collect());
        }
        let mut bytes = match self.backend.source_data(id) {
            Some(raw) => {
                match crate::peersession::decode_source(&raw).map_err(EngineError::Backend)? {
                    crate::peersession::Source::TorrentBytes { bytes } => Some(bytes),
                    crate::peersession::Source::Magnet { .. } => None,
                }
            }
            None => None,
        };
        if bytes.is_none() {
            bytes = self.backend.resolved_torrent_bytes(id);
        }
        let bytes = bytes.ok_or_else(|| {
            EngineError::Backend(format!(
                "cannot determine files for flat job without metadata: {id}"
            ))
        })?;
        let listed =
            crate::peersession::list_files_from_bytes(&bytes).map_err(EngineError::Backend)?;
        let only = self.pending_only.get(id);
        Ok(listed
            .into_iter()
            .map(|f| {
                let inc = only.map(|s| s.contains(&f.index)).unwrap_or(true);
                (f.path, inc)
            })
            .collect())
    }

    fn flat_delete_candidates(&self, id: &str, base: &str) -> Result<Vec<String>, EngineError> {
        let entries = self.flat_entries(id)?;
        let mut claims: HashSet<std::path::PathBuf> = HashSet::new();
        let global_save = self
            .store
            .load_settings()
            .map(|s| s.save_path)
            .unwrap_or_default();
        for (other_id, job) in &self.jobs {
            if other_id == id {
                continue;
            }
            let other_out = if job.output_dir.is_empty() {
                &global_save
            } else {
                &job.output_dir
            };
            let dir = std::path::PathBuf::from(content_dir(other_out, &job.folder));
            let files: Option<Vec<ListedFile>> = if let Some(handle) = job.handle.as_ref() {
                self.backend.file_list(handle)
            } else {
                self.backend.source_data(other_id).and_then(|raw| {
                    let source = crate::peersession::decode_source(&raw).ok()?;
                    match source {
                        crate::peersession::Source::TorrentBytes { bytes } => {
                            crate::peersession::list_files_from_bytes(&bytes).ok()
                        }
                        crate::peersession::Source::Magnet { .. } => None,
                    }
                })
            };
            for file in files.unwrap_or_default() {
                if let Ok(canon) = std::fs::canonicalize(dir.join(&file.path)) {
                    claims.insert(canon);
                }
            }
        }
        let root = std::path::Path::new(base);
        Ok(entries
            .into_iter()
            .filter(|(_, included)| *included)
            .filter_map(|(name, _)| {
                let path = root.join(&name);
                match std::fs::canonicalize(&path) {
                    Ok(canon) if claims.contains(&canon) => None,
                    _ => Some(name),
                }
            })
            .collect())
    }

    /// Delete only the listed files of a flat-layout job, never siblings in
    /// the shared save root. Symlinks resolving outside the root are skipped.
    fn safe_remove_flat_files(save_path: &str, files: &[String]) -> Result<(), EngineError> {
        use std::path::{Component, Path, PathBuf};
        let base = Path::new(save_path);
        let base_canon = match std::fs::canonicalize(base) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(StoreError::Io(e).into()),
        };
        let mut parent_dirs: Vec<PathBuf> = Vec::new();
        let mut problem: Option<EngineError> = None;
        for name in files {
            let rel = Path::new(name);
            let has_only_normal = rel
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
            if rel.is_absolute() || !has_only_normal {
                if problem.is_none() {
                    problem = Some(EngineError::Backend(format!(
                        "refusing to delete unsafe flat path: {name}"
                    )));
                }
                continue;
            }
            let path = base.join(rel);
            let canon = match std::fs::canonicalize(&path) {
                Ok(p) => p,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    if problem.is_none() {
                        problem = Some(StoreError::Io(e).into());
                    }
                    continue;
                }
            };
            if canon == base_canon || !canon.starts_with(&base_canon) {
                if problem.is_none() {
                    problem = Some(EngineError::Backend(format!(
                        "refusing to delete outside save root: {name}"
                    )));
                }
                continue;
            }
            if !canon.is_file() {
                continue;
            }
            if let Some(parent) = path.parent() {
                parent_dirs.push(parent.to_path_buf());
            }
            if let Err(e) = std::fs::remove_file(&path) {
                if problem.is_none() {
                    problem = Some(StoreError::Io(e).into());
                }
            }
        }
        parent_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        parent_dirs.dedup();
        for dir in parent_dirs {
            let Ok(canon) = std::fs::canonicalize(&dir) else {
                continue;
            };
            if canon == base_canon || !canon.starts_with(&base_canon) || !canon.is_dir() {
                continue;
            }
            let empty = std::fs::read_dir(&canon)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
            if empty {
                if let Err(e) = std::fs::remove_dir(&canon) {
                    log::warn!(
                        "engine: cannot remove empty folder {}: {e}",
                        canon.display()
                    );
                }
            }
        }
        match problem {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Only single normal relative components: never the save folder
    /// itself ("" or "."), a parent, an absolute path or a prefix.
    fn folder_is_removable(folder: &str) -> bool {
        let mut rel = std::path::PathBuf::new();
        for comp in std::path::Path::new(folder).components() {
            match comp {
                std::path::Component::Normal(part) => rel.push(part),
                _ => return false,
            }
        }
        !rel.as_os_str().is_empty()
    }

    fn safe_remove_dir(save_path: &str, folder: &str) -> Result<(), EngineError> {
        // Only normal relative components are allowed: never the save folder
        // itself, a parent, an absolute path or a prefix. Nested import roots
        // are fine; the canonical containment check below guards the target.
        if !Self::folder_is_removable(folder) {
            return Err(EngineError::Backend(format!(
                "refusing to delete unsafe folder: {folder}"
            )));
        }
        let rel: std::path::PathBuf = std::path::Path::new(folder)
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(part) => Some(part),
                _ => None,
            })
            .collect();
        let target = std::path::Path::new(save_path).join(&rel);
        if !target.exists() {
            return Ok(());
        }
        let base = std::fs::canonicalize(save_path).map_err(StoreError::Io)?;
        let canon = std::fs::canonicalize(&target).map_err(StoreError::Io)?;
        // Only a directory is removed: a plain file at that name is not ours.
        if canon != base && canon.starts_with(&base) && canon.is_dir() {
            std::fs::remove_dir_all(&canon).map_err(StoreError::Io)?;
        }
        Ok(())
    }

    pub fn save_all(&mut self) -> Result<(), EngineError> {
        let ids: Vec<String> = self.order.clone();
        let mut first_err: Option<EngineError> = None;
        for id in ids {
            let Some(job) = self.jobs.get(&id) else {
                continue;
            };
            if let Err(e) = self.save_job_resume(&id, job) {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        // The queue is saved even when one resume failed, so a single bad
        // job cannot wipe the order of all the others.
        if let Err(e) = self.store.save_queue(&self.order) {
            if first_err.is_none() {
                first_err = Some(e.into());
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Load saved resumes. A resume that cannot be read is shown as an
    /// `Error` job (and reported in the returned warnings) instead of hiding
    /// every other job. Returns one warning per unreadable resume.
    pub fn load_resumes(&mut self) -> Result<Vec<String>, EngineError> {
        let mut pending = Vec::new();
        let mut broken: Vec<(String, String)> = Vec::new();
        let mut warnings = Vec::new();
        for id in self.store.list_resumes()? {
            if self.jobs.contains_key(&id) {
                continue;
            }
            let bytes = match self.store.load_resume(&id) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let msg = format!("unreadable resume: {e}");
                    warnings.push(format!("{id}: {msg}"));
                    broken.push((id, msg));
                    continue;
                }
            };
            match serde_json::from_slice::<ResumeFile>(&bytes) {
                Ok(file) => pending.push((id, file)),
                Err(e) => {
                    let msg = format!("unreadable resume: {e}");
                    warnings.push(format!("{id}: {msg}"));
                    broken.push((id, msg));
                }
            }
        }
        // Saved queue order first; resumes the queue doesn't know append.
        let saved = self.store.load_queue().unwrap_or_default();
        let position = |id: &str| {
            saved
                .iter()
                .position(|known| known == id)
                .unwrap_or(usize::MAX)
        };
        pending.sort_by_key(|(id, _)| position(id));
        for (id, file) in pending {
            self.order.push(id.clone());
            let layout = file.layout_resolved();
            // Restore faithfully: an `Original` job keeps its stored
            // folder ("" for single-file), so restart resolves the same
            // path the backend downloaded to. Other layouts keep the
            // historical empty-means-default fallback.
            let folder = match layout {
                crate::store::ContentLayout::Original => file.folder.clone().unwrap_or_default(),
                _ => file
                    .folder
                    .clone()
                    .filter(|f| !f.is_empty())
                    .unwrap_or_else(|| data_folder_name(&file.name, &id)),
            };
            if let Some(only) = &file.only_files {
                self.pending_only
                    .insert(id.clone(), only.iter().copied().collect());
            }
            if let Some(order) = &file.file_priorities {
                self.pending_priorities.insert(id.clone(), order.clone());
            }
            if let Some(l) = file.limits.filter(|l| !l.is_default()) {
                self.limits.insert(id.clone(), l);
            }
            if file.forced && !file.paused {
                self.forced.insert(id.clone());
            }
            let state = if file.paused {
                JobState::Paused
            } else {
                JobState::Queued
            };
            self.jobs.insert(
                id.clone(),
                JobEntry {
                    name: file.name.clone(),
                    output_dir: file.output_dir.clone().unwrap_or_default(),
                    folder,
                    layout,
                    overwrite: false,
                    restored: true,
                    state,
                    error: None,
                    handle: None,
                    stats: TorrentStats::default(),
                    uploaded_total: file.uploaded_total,
                    last_uploaded: 0,
                    fetched_total: 0,
                    last_fetched: 0,
                    active_secs: file.active_secs,
                    seeded_secs: file.seeded_secs,
                    downloaded_session: 0,
                    downloaded_total: file.downloaded_total,
                    completed_at: file.completed_at,
                    added_at: file.added_at,
                },
            );
            if !file.paused
                && (self.forced.contains(&id)
                    || (self.disk_block.is_none()
                        && self.active_count() < self.caps.max_active as usize))
            {
                match self.admit_one(&id, Some(file)) {
                    Ok(()) => {}
                    Err(EngineError::NotReady(_)) => {}
                    Err(e) => {
                        if let Some(job) = self.jobs.get_mut(&id) {
                            job.state = JobState::Error;
                            job.error = Some(e.to_string());
                        }
                    }
                }
            }
        }
        broken.sort_by_key(|(id, _)| position(id));
        for (id, error) in broken {
            if self.jobs.contains_key(&id) {
                continue;
            }
            self.order.push(id.clone());
            let folder = data_folder_name(&id, &id);
            let name = id.clone();
            self.jobs.insert(
                id,
                JobEntry {
                    name,
                    output_dir: String::new(),
                    folder,
                    layout: crate::store::ContentLayout::Subfolder,
                    overwrite: false,
                    restored: true,
                    state: JobState::Error,
                    error: Some(error),
                    handle: None,
                    stats: TorrentStats::default(),
                    uploaded_total: 0,
                    last_uploaded: 0,
                    fetched_total: 0,
                    last_fetched: 0,
                    active_secs: 0,
                    seeded_secs: 0,
                    downloaded_session: 0,
                    downloaded_total: 0,
                    completed_at: None,
                    added_at: 0,
                },
            );
        }
        self.rebalance();
        Ok(warnings)
    }

    /// Advance accounting by the measured wall time since the last tick.
    /// Callers tick roughly once per second.
    pub fn tick(&mut self) {
        let now = Instant::now();
        let elapsed = self
            .last_tick
            .map(|t| now.duration_since(t).as_secs())
            .unwrap_or(0);
        self.last_tick = Some(now);
        self.tick_elapsed(elapsed);
    }

    /// Same as [`Engine::tick`] with an injected gap (deterministic tests).
    /// Gaps clamp at `MAX_TICK_GAP_SECS`.
    pub fn tick_elapsed(&mut self, elapsed: u64) {
        let elapsed = elapsed.min(MAX_TICK_GAP_SECS);
        let ratio = self.share_ratio;
        let time_limit = self.seed_time_secs;
        let now = now_unix();
        let mut pause_ids = Vec::new();
        let mut remove_ids = Vec::new();
        let mut finished: Vec<(String, String, u64)> = Vec::new();
        for id in self.order.clone() {
            let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
            if let Some(handle) = handle {
                let stats = self.backend.stats(&handle);
                let session_up = self.backend.session_uploaded(&handle);
                let mut stop = false;
                if let Some(job) = self.jobs.get_mut(&id) {
                    job.uploaded_total += session_up.saturating_sub(job.last_uploaded);
                    job.last_uploaded = session_up;
                    // Raw fetched counters reset when a handle pauses/resumes;
                    // accumulate the deltas so stats stay monotonic.
                    job.fetched_total += stats.fetched_bytes.saturating_sub(job.last_fetched);
                    job.last_fetched = stats.fetched_bytes;
                    // Speeds are bytes/sec: scale by the measured gap.
                    let gained = stats.down_speed.saturating_mul(elapsed);
                    job.downloaded_session += gained;
                    job.downloaded_total += gained;
                    job.active_secs += elapsed;
                    if job.state == JobState::Active
                        && stats.size_bytes > 0
                        && stats.downloaded_bytes >= stats.size_bytes
                    {
                        job.state = JobState::Done;
                        // First completion wins: pause/resume must not restart the clock.
                        if job.completed_at.is_none() {
                            job.completed_at = Some(now);
                            finished.push((id.clone(), job.name.clone(), stats.size_bytes));
                        }
                    }
                    if job.state == JobState::Done {
                        job.seeded_secs += elapsed;
                    }
                    // Seeding goals: ratio, time since done, or both. One-way:
                    // disabling a goal never auto-resumes.
                    let goal = match self.limits.get(&id) {
                        Some(l) if l.ratio > 0.0 => l.ratio,
                        _ => ratio,
                    };
                    let ratio_met = goal > 0.0
                        && job.state == JobState::Done
                        && stats.size_bytes > 0
                        && job.uploaded_total as f32 >= goal * stats.size_bytes as f32;
                    // Seed-time goal counts measured seeding ticks, the same counter the "Seeded For" display reads.
                    let time_met = time_limit > 0
                        && job.state == JobState::Done
                        && job.seeded_secs >= time_limit;
                    stop = ratio_met || time_met;
                    job.stats = stats;
                }
                if stop {
                    if self.seed_remove {
                        remove_ids.push(id);
                    } else {
                        if let Err(e) = self.backend.pause_torrent(&handle) {
                            log::warn!("engine: seed-goal pause failed for {id}: {e}");
                        }
                        pause_ids.push(id);
                    }
                }
            }
        }
        for id in pause_ids {
            if let Some(job) = self.jobs.get_mut(&id) {
                job.state = JobState::Paused;
            }
        }
        for (id, name, size_bytes) in finished {
            let dir = self.content_dir(&id).to_string_lossy().into_owned();
            self.completions.push(CompletedJob {
                id,
                name,
                size_bytes,
                dir,
            });
        }
        // Remove without deleting data; failures surface as job errors.
        for id in remove_ids {
            let name = self
                .jobs
                .get(&id)
                .map(|j| j.name.clone())
                .unwrap_or_default();
            match self.remove(&id, false) {
                Ok(()) => {}
                Err(e) => {
                    log::error!("engine: seed-goal remove failed for {id} ({name}): {e}");
                    if let Some(job) = self.jobs.get_mut(&id) {
                        job.state = JobState::Error;
                        job.error = Some(format!("seed goal remove of {name}: {e}"));
                    }
                    // Share-goal pause also survives a restart.
                    if let Some(job) = self.jobs.get(&id) {
                        if let Err(se) = self.save_job_resume(&id, job) {
                            log::error!(
                                "engine: cannot save failed job {id} after seed goal: {se}"
                            );
                        }
                    }
                }
            }
        }
        self.admit();
    }

    /// Downloads that finished since the last call, oldest first.
    pub fn take_completions(&mut self) -> Vec<CompletedJob> {
        std::mem::take(&mut self.completions)
    }

    /// Folder holding a job's content: its output dir (or the default save
    /// path) joined with its per-torrent folder.
    pub fn content_dir(&self, id: &str) -> std::path::PathBuf {
        let Some(job) = self.jobs.get(id) else {
            return std::path::PathBuf::new();
        };
        let base = if job.output_dir.is_empty() {
            self.store
                .load_settings()
                .map(|s| s.save_path)
                .unwrap_or_default()
        } else {
            job.output_dir.clone()
        };
        let mut path = std::path::PathBuf::from(base);
        if !job.folder.is_empty() && job.folder != "." {
            path.push(&job.folder);
        }
        path
    }

    /// Original magnet link when the job was added from one.
    pub fn source_magnet(&self, id: &str) -> Option<String> {
        let raw = self.backend.source_data(id)?;
        match crate::peersession::decode_source(&raw).ok()? {
            crate::peersession::Source::Magnet { link } if !link.is_empty() => Some(link),
            _ => None,
        }
    }

    /// Ids of jobs with a live backend handle (downloading or seeding).
    pub fn running_ids(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|id| {
                self.jobs
                    .get(*id)
                    .is_some_and(|j| matches!(j.state, JobState::Active | JobState::Done))
            })
            .cloned()
            .collect()
    }

    /// Push per-torrent speed caps (KiB/s, 0 = unlimited) to running jobs.
    /// Jobs missing from `limits` go back to unlimited. Only changes reach
    /// the backend.
    pub fn apply_torrent_limits(
        &mut self,
        limits: &std::collections::BTreeMap<String, (u32, u32)>,
    ) {
        for id in self.running_ids() {
            let mut want = limits.get(&id).copied().unwrap_or((0, 0));
            // A per-torrent override beats the group's cap for the direction
            // it sets; zero keeps the group (or unlimited).
            if let Some(own) = self.limits.get(&id) {
                if own.down_kbps > 0 {
                    want.0 = own.down_kbps;
                }
                if own.up_kbps > 0 {
                    want.1 = own.up_kbps;
                }
            }
            let have = self.applied_limits.get(&id).copied().unwrap_or((0, 0));
            if want == have {
                continue;
            }
            let Some(handle) = self.jobs.get(&id).and_then(|j| j.handle.clone()) else {
                continue;
            };
            if self.backend.set_torrent_limits(&handle, want.0, want.1) {
                self.applied_limits.insert(id, want);
            } else {
                log::debug!(
                    "engine: cannot apply speed limits down={} up={} to job {id} yet",
                    want.0,
                    want.1
                );
            }
        }
        self.applied_limits
            .retain(|id, _| self.jobs.contains_key(id));
    }

    /// First half of moving a job's files to `new_dir`: take it out of the
    /// backend (keeping its data) and describe the move. The caller moves
    /// the files without holding the engine lock and then calls
    /// [`Engine::relocate_finish`], whatever the outcome.
    pub fn relocate_begin(&mut self, id: &str, new_dir: &str) -> Result<RelocatePlan, EngineError> {
        let (handle, folder, was_paused) = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            if self.moving.contains(id) {
                return Err(EngineError::Backend(format!("{id} is already moving")));
            }
            (
                job.handle.clone(),
                job.folder.clone(),
                job.state == JobState::Paused,
            )
        };
        let Some(handle) = handle else {
            return Err(EngineError::Backend(format!("{id} has no data to move")));
        };
        let files: Vec<String> = self
            .backend
            .file_list(&handle)
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.path)
            .collect();
        let old_base = self.content_dir(id);
        let mut new_base = std::path::PathBuf::from(new_dir);
        if !folder.is_empty() && folder != "." {
            new_base.push(&folder);
        }
        if old_base == new_base {
            return Err(EngineError::Backend("already in that folder".to_owned()));
        }
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
        }
        self.backend.remove_torrent(&handle)?;
        self.applied_limits.remove(id);
        self.moving.insert(id.to_owned());
        if let Some(job) = self.jobs.get_mut(id) {
            job.handle = None;
            job.state = JobState::Paused;
        }
        Ok(RelocatePlan {
            id: id.to_owned(),
            old_base,
            new_base,
            files,
            new_output_dir: new_dir.to_owned(),
            was_paused,
        })
    }

    /// Second half of a move. On success the job points at the new folder;
    /// on failure it goes back to the old one. Either way it is re-admitted
    /// (files are checked, then seeding continues) and a failure message is
    /// returned.
    pub fn relocate_finish(
        &mut self,
        plan: &RelocatePlan,
        moved: Result<(), String>,
    ) -> Option<String> {
        self.moving.remove(&plan.id);
        let failure = moved.err();
        if let Some(job) = self.jobs.get_mut(&plan.id) {
            if failure.is_none() {
                job.output_dir = plan.new_output_dir.clone();
            }
            // Existing files are reused and verified, not rewritten.
            job.overwrite = true;
            job.handle = None;
            job.state = if plan.was_paused {
                JobState::Paused
            } else {
                JobState::Queued
            };
        }
        if let Some(job) = self.jobs.get(&plan.id) {
            if let Err(e) = self.save_job_resume(&plan.id, job) {
                log::error!("engine: cannot save job {} after relocate: {e}", plan.id);
            }
        }
        if !plan.was_paused {
            self.admit();
        }
        failure
    }

    /// Snapshot needed to verify a job's local files without holding the
    /// engine lock, and to plan a safe relocation.
    pub fn location_context(&self, id: &str) -> Result<JobLocation, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let bytes = self
            .backend
            .source_data(id)
            .and_then(|raw| match crate::peersession::decode_source(&raw) {
                Ok(crate::peersession::Source::TorrentBytes { bytes }) => Some(bytes),
                _ => None,
            })
            .or_else(|| self.backend.resolved_torrent_bytes(id));
        let selected = self.pending_only.get(id).cloned().or_else(|| {
            job.handle
                .as_ref()
                .and_then(|h| self.backend.current_only(h))
                .map(|v| v.into_iter().collect())
        });
        let files = self
            .file_list(id)?
            .map(|list| list.into_iter().map(|f| f.path).collect())
            .unwrap_or_default();
        Ok(JobLocation {
            id: id.to_owned(),
            output_dir: job.output_dir.clone(),
            folder: job.folder.clone(),
            layout: job.layout,
            content_dir: self.content_dir(id),
            bytes,
            selected,
            files,
        })
    }

    /// Context for Force recheck: torrent bytes, content root, selected files
    /// and whether the job was paused. Run verification without the lock and
    /// hand the report to [`Engine::apply_recheck`].
    pub fn recheck_context(&self, id: &str) -> Result<RecheckContext, EngineError> {
        if self.moving.contains(id) {
            return Err(EngineError::Backend(format!(
                "{id} is being moved; try again when the move finishes"
            )));
        }
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let loc = self.location_context(id)?;
        let bytes = loc.bytes.ok_or_else(|| {
            EngineError::Backend(format!("{id}: torrent metadata is not available yet"))
        })?;
        Ok(RecheckContext {
            id: id.to_owned(),
            bytes,
            content_dir: loc.content_dir,
            selected: loc.selected,
            priorities: self.pending_priorities.get(id).cloned().or_else(|| {
                job.handle
                    .as_ref()
                    .and_then(|h| self.backend.current_priorities(h))
            }),
            was_paused: job.state == JobState::Paused,
        })
    }

    /// Apply a Force recheck report. If pieces are missing or damaged the
    /// job is re-admitted from its existing files so the backend repairs
    /// them; pause state, selection, priorities, limits and force-start stay
    /// as they were. Returns true when a repair was started.
    pub fn apply_recheck(
        &mut self,
        ctx: &RecheckContext,
        report: &crate::verification::VerificationReport,
    ) -> Result<bool, EngineError> {
        if self.moving.contains(&ctx.id) {
            return Err(EngineError::Backend(format!(
                "{} is being moved; try again when the move finishes",
                ctx.id
            )));
        }
        if report.complete {
            return Ok(false);
        }
        let id = ctx.id.clone();
        let (handle, state) = {
            let job = self
                .jobs
                .get(&id)
                .ok_or_else(|| EngineError::UnknownId(id.clone()))?;
            (job.handle.clone(), job.state)
        };
        let was_paused = state == JobState::Paused;
        // Running jobs repair right away, forced jobs keep bypassing the
        // queue, and paused jobs need a handle to hash-check before pausing
        // again. Other queued jobs keep their place and wait for a slot.
        let immediate =
            matches!(state, JobState::Active | JobState::Paused) || self.forced.contains(&id);
        if let Some(job) = self.jobs.get(&id) {
            self.save_job_resume(&id, job)?;
        }
        if let Some(handle) = &handle {
            self.backend.remove_torrent(handle)?;
        }
        self.applied_limits.remove(&id);
        if let Some(selected) = &ctx.selected {
            self.pending_only.insert(id.clone(), selected.clone());
        }
        if let Some(priorities) = &ctx.priorities {
            self.pending_priorities
                .insert(id.clone(), priorities.clone());
        }
        if let Some(job) = self.jobs.get_mut(&id) {
            job.handle = None;
            job.overwrite = true;
            job.error = None;
            job.state = JobState::Queued;
        }
        // Resume file carries the source; it was saved just above.
        if immediate {
            self.admit_one(&id, None)?;
        }
        if was_paused {
            if let Some(job) = self.jobs.get(&id) {
                self.save_job_resume(&id, job)?;
            }
            let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
            if let Some(handle) = handle {
                self.backend.pause_torrent(&handle)?;
            }
            if let Some(job) = self.jobs.get_mut(&id) {
                job.state = JobState::Paused;
            }
        }
        if let Some(job) = self.jobs.get(&id) {
            self.save_job_resume(&id, job)?;
        }
        self.admit();
        Ok(true)
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.order
            .iter()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                let live = matches!(job.state, JobState::Active | JobState::Done);
                let checking = job.state == JobState::Active
                    && job
                        .handle
                        .as_ref()
                        .is_some_and(|h| self.backend.is_checking(h));
                let stats = &job.stats;
                let progress = if stats.size_bytes == 0 {
                    0.0
                } else {
                    (stats.downloaded_bytes as f32 / stats.size_bytes as f32 * 100.0).min(100.0)
                };
                let eta_secs =
                    if live && stats.down_speed > 0 && stats.size_bytes > stats.downloaded_bytes {
                        Some((stats.size_bytes - stats.downloaded_bytes) / stats.down_speed)
                    } else {
                        None
                    };
                let state = if checking {
                    JobState::Checking
                } else {
                    job.state
                };
                let ratio = if stats.size_bytes > 0 {
                    job.uploaded_total as f32 / stats.size_bytes as f32
                } else {
                    0.0
                };
                Some(Job {
                    id: id.clone(),
                    name: job.name.clone(),
                    size_bytes: stats.size_bytes,
                    progress,
                    down_speed: if live { stats.down_speed } else { 0 },
                    up_speed: if live { stats.up_speed } else { 0 },
                    peers: if live { stats.peers } else { 0 },
                    eta_secs,
                    state,
                    error: job.error.clone(),
                    uploaded_total: job.uploaded_total,
                    downloaded_bytes: stats.downloaded_bytes,
                    fetched_bytes: job.fetched_total,
                    ratio,
                    added_at: job.added_at,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod path_key_tests {
    use super::*;

    #[test]
    fn destination_keys_follow_platform_case_and_name_rules() {
        let base = target_key("/save", "Show");
        assert_eq!(base, target_key_raw("/save/Show"));
        #[cfg(any(windows, target_os = "macos"))]
        assert_eq!(base, target_key("/save", "show"));
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_ne!(base, target_key("/save", "show"));
        #[cfg(windows)]
        assert_eq!(target_key("/save", "name"), target_key("/save", "name."));
        #[cfg(not(windows))]
        assert_ne!(target_key("/save", "name"), target_key("/save", "name."));
    }

    #[test]
    fn overlap_detects_nested_paths_but_not_sibling_prefixes() {
        let base = target_key("/save", "Show");
        let nested = target_key("/save", "Show/Sub");
        let sibling = target_key("/save", "Show2");
        assert!(paths_overlap(&base, &base));
        assert!(paths_overlap(&base, &nested));
        assert!(paths_overlap(&nested, &base));
        assert!(!paths_overlap(&base, &sibling));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_backslash_is_part_of_the_file_name() {
        let base = target_key("/save", "a");
        let named = target_key("/save", "a\\b");
        assert!(!paths_overlap(&base, &named));
    }

    #[cfg(unix)]
    #[test]
    fn overlap_handles_the_filesystem_root() {
        let root = target_key_raw("/");
        let nested = target_key("/save", "Show");
        assert!(paths_overlap(&root, &nested));
        assert!(paths_overlap(&nested, &root));
        assert!(paths_overlap(&root, &root));
    }
}
