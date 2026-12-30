use crate::disk_forecast::{NeedFile, Remaining, SpaceNeed};
use crate::file_marks::FileMarks;
use crate::guarded_storage::{Expect, FileId, Stamp};
use crate::library_folders::{self, LibraryFolders};
use crate::peersession::{is_padding_path, ListedFile};
use crate::presence::{Check, Checker};
use crate::store::{Settings, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub enum EngineError {
    UnknownId(String),
    Duplicate(String),
    BadResume(String),
    /// Backend cannot start this job yet (for example a magnet without
    /// metadata). Not an error: the job stays queued and is retried.
    NotReady(String),
    Backend(String),
    /// A guarded open found files that differ from what was checked.
    Refused(String),
    /// The network gate is closed (the VPN is down): nothing may start.
    NetworkDown,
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
            EngineError::Refused(e) => write!(f, "{e}"),
            EngineError::NetworkDown => write!(f, "waiting for VPN"),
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
    /// Held: none of the downloaded files are where they were.
    Missing,
    /// Held: some of the downloaded files are gone.
    PartlyMissing,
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
    /// Set while a running download has received nothing for a while.
    pub stalled: Option<Stalled>,
    pub priority: Priority,
}

/// A running download that gets no data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stalled {
    pub secs: u64,
    /// What is known about the cause.
    pub reason: String,
}

/// Why a running download gets no data, as far as its peers tell.
fn stall_reason(stats: &TorrentStats) -> String {
    match (stats.peers, stats.seeds, stats.peers_seen) {
        (0, _, 0) => "no peers found".to_owned(),
        (0, _, 1) => "the only peer found cannot be reached".to_owned(),
        (0, _, seen) => format!("none of the {seen} peers found can be reached"),
        (1, 0, _) => "1 peer connected, it does not have everything".to_owned(),
        (peers, 0, _) => format!("{peers} peers connected, none has everything"),
        (1, _, _) => "1 peer connected, not sending".to_owned(),
        (peers, _, _) => format!("{peers} peers connected, none is sending"),
    }
}

/// Shown on a job the VPN kill switch paused, while the VPN is away.
pub const VPN_WAITING: &str = "Waiting for VPN";
/// Shown on a job paused because the network is metered.
pub const METERED_WAITING: &str = "Waiting for an unmetered network";

impl Job {
    /// Paused by the VPN kill switch or for a metered network: it comes back
    /// by itself, and "Pause" still applies (it becomes the user's own pause).
    pub fn waits_for_vpn(&self) -> bool {
        self.state == JobState::Paused
            && matches!(self.error.as_deref(), Some(VPN_WAITING | METERED_WAITING))
    }

    /// Paused and staying so until the user resumes it.
    pub fn is_user_paused(&self) -> bool {
        self.state == JobState::Paused && !self.waits_for_vpn()
    }

    /// Would "Start" do something?
    pub fn can_start(&self) -> bool {
        self.is_user_paused() || self.state == JobState::Error
    }

    /// Would "Stop" do something?
    pub fn can_stop(&self) -> bool {
        matches!(
            self.state,
            JobState::Active | JobState::Queued | JobState::Checking
        ) || self.waits_for_vpn()
    }

    /// Connected to peers: downloading, or seeding once done.
    pub fn is_live(&self) -> bool {
        matches!(self.state, JobState::Active | JobState::Done)
    }

    /// Seeding, or a finished torrent the user (or a seeding goal) paused.
    pub fn is_finished(&self) -> bool {
        self.state == JobState::Done || (self.state == JobState::Paused && self.progress >= 100.0)
    }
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
    /// Oldest first.
    pub activity: Vec<crate::activity::Event>,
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

/// Which queued torrents start first. Does not touch file priorities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

impl Priority {
    pub const ALL: [Priority; 4] = [Self::Low, Self::Normal, Self::High, Self::Urgent];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Normal => "Normal",
            Self::High => "High",
            Self::Urgent => "Urgent",
        }
    }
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
    /// Seeding time goal in minutes for this torrent.
    #[serde(default)]
    pub seed_minutes: u32,
}

impl TorrentLimits {
    pub fn is_default(&self) -> bool {
        self.down_kbps == 0 && self.up_kbps == 0 && self.ratio <= 0.0 && self.seed_minutes == 0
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
    /// Piece order chosen for this torrent; `None` follows the global setting.
    pub sequential: Option<bool>,
}

/// Per-add options. Defaults are "start now, all files, default order".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AddOptions {
    pub paused: bool,
    pub only_files: Option<HashSet<usize>>,
    pub priorities: Option<Vec<usize>>,
    /// Where the content lands. `Subfolder` is the historical behavior.
    pub layout: crate::store::ContentLayout,
    pub priority: Priority,
    /// This torrent's own limits and seeding goals.
    pub limits: TorrentLimits,
    /// Piece order for this torrent; `None` follows the global setting.
    pub sequential: Option<bool>,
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

pub(crate) fn target_key_raw(raw: &str) -> String {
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

pub(crate) fn paths_overlap(a: &str, b: &str) -> bool {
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
/// Empty input or zero buckets give an empty bar; with more buckets than
/// pieces each piece spans several cells, so the bar is always filled to scale.
pub fn downsample_pieces(have: &[bool], buckets: usize) -> Vec<f32> {
    if have.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let n = have.len();
    (0..buckets)
        .map(|i| {
            let start = i * n / buckets;
            let end = ((i + 1) * n / buckets).max(start + 1).min(n);
            have[start..end].iter().filter(|b| **b).count() as f32 / (end - start) as f32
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

fn hold_status(hold: &Hold, dir: &std::path::Path) -> (JobState, String) {
    if hold.bring_back {
        let text = "Bringing it back did not finish; use Locate files… to choose its folder";
        return (JobState::Missing, text.to_owned());
    }
    let dir = dir.display();
    let names = hold.missing.join(", ");
    if !hold.missing.is_empty() && hold.missing.len() < hold.expected {
        (
            JobState::PartlyMissing,
            format!(
                "Partly missing: {} of {} downloaded file(s) are not in {dir}: {names}",
                hold.missing.len(),
                hold.expected
            ),
        )
    } else if names.is_empty() {
        (
            JobState::Missing,
            format!("Missing files, expected in {dir}"),
        )
    } else {
        (
            JobState::Missing,
            format!("Missing files, expected in {dir}: {names}"),
        )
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
    /// Open over existing files in `root`, writing only what `plan` allows.
    fn add_guarded(
        &mut self,
        _infohash: &str,
        _root: &std::path::Path,
        _root_id: FileId,
        _plan: Vec<Expect>,
    ) -> Result<Self::Handle, EngineError> {
        Err(EngineError::Backend(
            "guarded opens are not supported".to_owned(),
        ))
    }
    /// `add_guarded` for a folder nothing changed in: the saved list of pieces
    /// is believed, as with any other torrent.
    fn reopen_guarded(
        &mut self,
        infohash: &str,
        root: &std::path::Path,
        root_id: FileId,
        plan: Vec<Expect>,
    ) -> Result<Self::Handle, EngineError> {
        self.add_guarded(infohash, root, root_id, plan)
    }
    /// Whether it can tell the files of an open torrent from others at all.
    /// PeerSession does; for a backend that cannot, they are taken as they are.
    fn marks_files(&self) -> bool {
        false
    }
    /// Which files on disk are the torrent's; `None` when it was never opened.
    fn file_marks(&self, _infohash: &str) -> Option<FileMarks> {
        None
    }
    /// Those of an earlier run, or `None` to forget them.
    fn set_file_marks(&mut self, _infohash: &str, _marks: Option<FileMarks>) {}
    /// Kept files, each with a piece where their bytes differ from what was
    /// downloaded since the torrent was last started.
    fn differing(&self, _infohash: &str) -> Vec<(usize, u64)> {
        Vec::new()
    }
    fn pause_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError>;
    /// Write the list of finished pieces to disk now, if there is news.
    fn save_pieces(&self, _handle: &Self::Handle) {}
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
    /// Source and magnet metadata of a job read from its resume, before any open.
    fn remember_restored(&mut self, _infohash: &str, _source: &[u8], _metadata: Option<&[u8]>) {}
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
    /// Trackers added by hand, used from the next open on.
    fn set_extra_trackers(&mut self, _infohash: &str, _trackers: &[String]) {}
    /// The trackers this torrent gets without the ones added by hand.
    fn known_trackers(&self, _infohash: &str) -> Vec<String> {
        Vec::new()
    }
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
    fn snapshot(&self, handle: &Self::Handle) -> Snapshot {
        Snapshot {
            stats: self.stats(handle),
            checking: self.is_checking(handle),
            progress: self.file_progress(handle),
        }
    }
    fn resume_data(&self, handle: &Self::Handle) -> Vec<u8>;
}

/// One look at a torrent: numbers taken apart can come from both sides of the
/// end of a check, and bytes that were looked at then pass for downloaded ones.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub stats: TorrentStats,
    pub checking: bool,
    pub progress: Vec<u64>,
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
    /// Payload bytes received, across sessions.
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
    /// A paused job that is finished, so it still is after a restart. `None`:
    /// saved before this was kept.
    #[serde(default)]
    finished: Option<bool>,
    /// Selected file indexes (None = all files).
    #[serde(default)]
    only_files: Option<Vec<usize>>,
    /// Download priority order (None = default order).
    #[serde(default)]
    file_priorities: Option<Vec<usize>>,
    /// Per-torrent speed/ratio overrides.
    #[serde(default)]
    limits: Option<TorrentLimits>,
    /// Per-torrent piece order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sequential: Option<bool>,
    /// Force-started jobs ignore the active-download limit.
    #[serde(default)]
    forced: bool,
    /// Downloaded bytes per file, as last seen.
    #[serde(default)]
    progress: Vec<u64>,
    /// Set while held for missing files; `paused` is then true for older versions.
    #[serde(default)]
    hold: Option<SavedHold>,
    /// Index and length of files that were there before the torrent was put
    /// over them and are not verified yet: never written to until they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    protected: Vec<(usize, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept_seen: Option<KeptSeen>,
    /// Torrent bytes of a magnet job, so a restart needs no lookup.
    #[serde(default)]
    metadata: Option<Vec<u8>>,
    /// Finished, but its move, command and history entry have not run yet;
    /// `true` when only the history is left to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unhandled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marks: Option<FileMarks>,
    /// The "skip these files" settings still have to be applied.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skip_files: bool,
    #[serde(default)]
    priority: Priority,
    /// Added from a second copy of this torrent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_trackers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    activity: Vec<crate::activity::Event>,
}

/// The file kept for a removed download.
#[derive(Serialize, Deserialize)]
struct Kept {
    resume: ResumeFile,
    tags: Vec<String>,
    /// The speed group it was in, put back with the tags.
    #[serde(default)]
    group: Option<String>,
}

/// A removed download that Locate can bring back.
pub struct Removed {
    resume: ResumeFile,
    pub tags: Vec<String>,
    pub group: Option<String>,
}

impl Removed {
    pub fn name(&self) -> &str {
        &self.resume.name
    }

    /// Bring it back paused; `false` when it was already.
    pub fn pause(&mut self) -> bool {
        self.resume.forced = false;
        !std::mem::replace(&mut self.resume.paused, true)
    }

    /// The .torrent bytes, when they were known at removal.
    pub fn torrent(&self) -> Option<Vec<u8>> {
        match self.source() {
            Some(crate::peersession::Source::TorrentBytes { bytes }) => Some(bytes),
            _ => self.resume.metadata.clone(),
        }
    }

    pub fn magnet(&self) -> Option<String> {
        match self.source()? {
            crate::peersession::Source::Magnet { link } => Some(link),
            _ => None,
        }
    }

    fn source(&self) -> Option<crate::peersession::Source> {
        serde_json::from_value(self.resume.backend.clone()?).ok()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct SavedHold {
    paused: bool,
    forced: bool,
    /// A bring back that has not opened its files yet; see `Hold`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bring_back: bool,
}

/// The protected files, and those the app had finished, as they were when the
/// torrent was last opened: folder, then index, length and time of change (ns)
/// of each. Nothing is written to them, so any difference is someone else's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct KeptSeen(String, Vec<(usize, u64, u64)>);

impl KeptSeen {
    fn new(root: &std::path::Path, plan: &[Expect], finished: impl Fn(usize) -> bool) -> Self {
        let files = plan.iter().enumerate().filter_map(|(i, expect)| {
            let (len, mtime) = match expect {
                Expect::Protected { len, mtime, .. } => (len, mtime),
                Expect::Writable { len, mtime, .. } if finished(i) => (len, mtime),
                _ => return None,
            };
            let since = mtime.duration_since(UNIX_EPOCH).unwrap_or_default();
            Some((i, *len, since.as_nanos() as u64))
        });
        Self(root.to_string_lossy().into_owned(), files.collect())
    }

    /// The files are as `before` says. One finished since then is not in it,
    /// which costs one full check.
    fn unchanged_since(&self, before: &Self) -> bool {
        self.0 == before.0 && self.1.iter().all(|file| before.1.contains(file))
    }
}

/// Which downloaded files are gone; empty until a check has named them.
#[derive(Debug, Clone, Default)]
struct Hold {
    missing: Vec<String>,
    expected: usize,
    /// Brought back but never opened: the saved place is only where the files
    /// were once, so nothing found there may end the hold. A reattach does.
    bring_back: bool,
}

/// What a job knows about its files on disk.
#[derive(Debug, Clone, Default)]
struct DiskState {
    /// Unique per queue entry, so a late result cannot apply to a re-added job.
    generation: u64,
    progress: Vec<u64>,
    /// Used to look for the files while `progress` is empty: an older version
    /// saved only that the torrent finished once. Proves nothing about a file.
    guess: Vec<u64>,
    /// `progress` as the tick last wrote it to the resume.
    saved: Vec<u64>,
    metadata: Option<Vec<u8>>,
    hold: Option<Hold>,
    protected: Vec<(usize, u64)>,
    kept_seen: Option<KeptSeen>,
    /// Seconds without a new piece since a kept file was seen to differ.
    blocked_secs: u64,
    /// Waiting for the first look at its files; the queue skips it.
    unchecked: bool,
    /// The look could not be handed to the checker; try again next tick.
    resend: bool,
    /// Opened paused by a reattach: start it once librqbit has checked it.
    start_when_checked: bool,
}

/// A kept file counts as downloaded, also while part of it is not verified.
fn with_protected(mut progress: Vec<u64>, protected: &[(usize, u64)]) -> Vec<u64> {
    for &(i, len) in protected {
        progress.resize(progress.len().max(i + 1), 0);
        progress[i] = len;
    }
    progress
}

impl ResumeFile {
    fn layout_resolved(&self) -> crate::store::ContentLayout {
        use crate::store::ContentLayout;
        self.layout.unwrap_or(match self.folder.as_deref() {
            Some(".") | Some("") => ContentLayout::NoSubfolder,
            _ => ContentLayout::Subfolder,
        })
    }

    /// An `Original` job keeps its stored folder ("" for single-file), so a
    /// restart resolves the same path the backend downloaded to. Other layouts
    /// keep the historical empty-means-default fallback.
    fn folder_resolved(&self, id: &str) -> String {
        let folder = self.folder.clone().unwrap_or_default();
        if folder.is_empty() && self.layout_resolved() != crate::store::ContentLayout::Original {
            return data_folder_name(&self.name, id);
        }
        folder
    }
}

/// Where a saved torrent has its files; `None` when that is not known.
pub(crate) fn saved_files(store: &Store, id: &str) -> Option<Vec<std::path::PathBuf>> {
    let resume: ResumeFile = serde_json::from_slice(&store.load_resume(id).ok()?).ok()?;
    let dir = match resume.output_dir.clone().filter(|dir| !dir.is_empty()) {
        Some(dir) => dir,
        None => store.load_settings().ok()?.save_path,
    };
    let root = std::path::PathBuf::from(content_dir(&dir, &resume.folder_resolved(id)));
    let tags = Vec::new();
    let torrent = Removed {
        resume,
        tags,
        group: None,
    }
    .torrent()?;
    let (_, files) = crate::reattach::torrent_files(&torrent).ok()?;
    Some(files.iter().map(|f| root.join(&f.path)).collect())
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
    /// `stats` were taken during a check, or not yet since the last open.
    checking: bool,
    /// Seconds a running download has gone without data.
    idle_secs: u64,
    priority: Priority,
    extra_trackers: Vec<String>,
    activity: Vec<crate::activity::Event>,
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
    disk: DiskState,
    /// Saved as finished and not opened since, so there are no stats yet.
    finished_on_load: bool,
    /// See `ResumeFile::unhandled`.
    unhandled: Option<bool>,
}

impl<H> JobEntry<H> {
    /// Completed once and still whole, so starting it only seeds.
    fn is_complete(&self) -> bool {
        self.completed_at.is_some()
            && (self.finished_on_load
                || (!self.checking
                    && self.stats.size_bytes > 0
                    && self.stats.downloaded_bytes >= self.stats.size_bytes))
    }

    /// Add what arrived since the last look. A smaller count has started over.
    fn add_fetched(&mut self, count: u64) {
        let got = count.checked_sub(self.last_fetched).unwrap_or(count);
        self.last_fetched = count;
        self.fetched_total += got;
        self.downloaded_session += got;
        self.downloaded_total += got;
    }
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
    /// Added without a choice of files, and the list is not known yet.
    unchosen: HashSet<String>,
    /// The next add of these carries the files the user chose.
    chosen: HashSet<String>,
    /// A metered network is in use and the settings say to pause.
    metered_hold: bool,
    /// Resumed by the user while `metered_hold` is on.
    metered_allowed: HashSet<String>,
    order: Vec<String>,
    share_ratio: f32,
    seed_time_secs: u64,
    /// When a seeding goal is met: remove the job (false pauses it).
    seed_remove: bool,
    /// Seconds without data after which a download counts as stalled; 0 = never.
    stall_after: u64,
    /// A stalled download lends its slot to the next one in the queue.
    smart_queue: bool,
    last_tick: Option<Instant>,
    /// Per-torrent overrides; absent means all-global.
    limits: HashMap<String, TorrentLimits>,
    /// Per-torrent piece order; absent means the global setting.
    sequential: HashMap<String, bool>,
    /// Jobs started with "force start": they bypass the queue limit and do
    /// not use up one of its slots.
    forced: HashSet<String>,
    /// Plain-language reason new downloads are held (low disk space).
    /// `None` when admission is open.
    disk_block: Option<String>,
    /// Jobs that reached Done since the last `take_completions`.
    completions: Vec<CompletedJob>,
    /// Jobs removed since the last `take_removed`.
    removed_ids: Vec<String>,
    /// Job ids a completion was already queued for this run, so a restored
    /// job (completion time kept, no fresh completion) is distinguishable at
    /// the seed-goal removal boundary.
    completions_sent: HashSet<String>,
    /// Jobs whose files are being relocated; they stay out of admission.
    moving: HashSet<String>,
    /// Alive while the caller of a move holds its plan, so until the old files
    /// are cleaned up too.
    moves: HashMap<String, std::sync::Weak<()>>,
    /// Per-torrent caps last pushed to the backend (KiB/s), so unchanged
    /// limits are not re-applied every tick.
    applied_limits: HashMap<String, (u32, u32)>,
    /// The job a Locate or Download again is working on.
    busy: Arc<Mutex<Option<String>>>,
    generations: u64,
    checker: Checker,
    ticks: u64,
    /// Removed torrents whose files are still being deleted.
    deleting: Vec<RunningDelete>,
    /// Waiting torrents, to see whether a delete reaches them by another name.
    alias_looks: HashMap<String, RealPlace>,
    /// Shared network gate: `true` = traffic allowed. While it is closed
    /// (VPN kill switch) `may_start` is false for every job, so the queue,
    /// startup restore and force start leave jobs where they are.
    network_gate: Arc<AtomicBool>,
    /// Jobs `pause_for_vpn` paused, so `resume_after_vpn` leaves the ones the
    /// user paused alone.
    vpn_paused: Vec<String>,
}

struct RunningDelete {
    held: std::sync::Weak<()>,
    place: OtherFolder,
    /// Looked up once, when the first torrent has to wait for it.
    real: Option<RealPlace>,
}

/// How long a drive may take to say where a folder really is.
pub(crate) const LOOKUP_LIMIT: Duration = Duration::from_secs(10);

/// Where `place` is with every link followed (a link, a mapped drive). A thread
/// of its own asks the disk, as that can take for ever.
struct RealPlace {
    place: OtherFolder,
    asked: Instant,
    found: Arc<std::sync::OnceLock<Option<OtherFolder>>>,
}

impl RealPlace {
    fn ask(place: OtherFolder) -> Self {
        let found = Arc::new(std::sync::OnceLock::new());
        let (answer, asked) = (found.clone(), place.clone());
        let thread = std::thread::Builder::new();
        let thread = thread.spawn(move || answer.set(crate::reattach::really_one(&asked)));
        if let Err(e) = thread {
            log::warn!("engine: cannot look up {}: {e}", place.dir.display());
        }
        Self {
            place,
            asked: Instant::now(),
            found,
        }
    }

    /// `None`: ask again. `Some(None)`: it cannot be told, so go by the names.
    fn answer(&self) -> Option<Option<&OtherFolder>> {
        match self.found.get() {
            Some(real) => Some(real.as_ref()),
            None => (self.asked.elapsed() > LOOKUP_LIMIT).then_some(None),
        }
    }
}

/// One Locate or Download again at a time; released on drop, also after a panic.
#[derive(Debug)]
pub struct BusyGuard(Arc<Mutex<Option<String>>>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Another torrent's folder, for the rule that no two torrents share files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherFolder {
    pub id: String,
    pub name: String,
    pub dir: std::path::PathBuf,
    pub flat: bool,
    pub files: Option<Vec<String>>,
}

/// Name of the first torrent that claims something this one would use. A
/// torrent with its own folder claims all of it, a flat one only its files.
pub fn folder_clash<'a>(
    dir: &std::path::Path,
    flat: bool,
    files: &[String],
    others: &'a [OtherFolder],
) -> Option<&'a str> {
    let key = |path: &std::path::Path| target_key_raw(&path.to_string_lossy());
    let own = key(dir);
    let mine: Vec<String> = if flat {
        files.iter().map(|f| key(&dir.join(f))).collect()
    } else {
        vec![own.clone()]
    };
    let claims = |o: &OtherFolder| {
        let folder = key(&o.dir);
        // Their files are not known yet: go by where they are saved.
        if o.flat && o.files.is_none() {
            return paths_overlap(&folder, &own);
        }
        // Through a link, a file can lie outside its torrent's own folder.
        let theirs = o.files.iter().flatten().map(|f| key(&o.dir.join(f)));
        (!o.flat)
            .then_some(folder)
            .into_iter()
            .chain(theirs)
            .any(|t| mine.iter().any(|m| paths_overlap(m, &t)))
    };
    others.iter().find(|o| claims(o)).map(|o| o.name.as_str())
}

/// Where a torrent's files are and what was downloaded of them.
#[derive(Debug, Clone)]
pub struct Placement {
    pub torrent: Vec<u8>,
    pub output_dir: String,
    pub folder: String,
    pub layout: crate::store::ContentLayout,
    pub selected: Option<Vec<usize>>,
    pub progress: Vec<u64>,
}

/// Taken under the engine lock for one Locate or Download again.
#[derive(Debug)]
pub struct ReattachContext {
    pub id: String,
    pub generation: u64,
    pub placement: Placement,
    pub others: Vec<OtherFolder>,
    pub busy: BusyGuard,
}

/// The checked new home of a held torrent, ready to be opened.
#[derive(Debug)]
pub struct Checked {
    pub output_dir: String,
    pub folder: String,
    pub layout: crate::store::ContentLayout,
    /// The real path of the folder that was checked, and its identity.
    pub root: std::path::PathBuf,
    pub root_id: FileId,
    pub plan: Vec<Expect>,
    pub files: Vec<String>,
    pub progress: Vec<u64>,
    /// Kept files with bytes that no piece could vouch for.
    pub unchecked: Vec<(String, u64)>,
    /// Every wanted file is whole, so there is nothing left to download.
    pub complete: bool,
    /// The other torrents as they were seen, and where their files really are.
    pub others: Vec<OtherFolder>,
    pub claims: Vec<OtherFolder>,
}

/// A download that just finished, for post-completion actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedJob {
    pub id: String,
    pub name: String,
    pub size_bytes: u64,
    /// Folder that held the job's content when it finished.
    pub dir: String,
    /// `Engine::generation` of the job.
    pub generation: u64,
    /// Unix time the job finished, if recorded.
    pub completed_at: Option<u64>,
    /// The job's file list (paths relative to `dir`) captured while it was
    /// still in the queue, for jobs removed at their seeding goal.
    pub video_files: Vec<String>,
    /// History-only snapshot for a restored job removed at its seeding
    /// goal: completion actions (move, script) already ran when it first
    /// finished, so they must not run again. Also for a torrent whose files
    /// were all there already: nothing was downloaded.
    pub history_only: bool,
}

/// The history-relevant fields of one job (see `Engine::history_snapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobHistorySnapshot {
    pub content_dir: std::path::PathBuf,
    pub completed_at: Option<u64>,
    pub done: bool,
    /// File paths relative to `content_dir`.
    pub files: Vec<String>,
}

/// Snapshot for verification and safe relocation (PT-11 / PT-12).
#[derive(Debug, Clone)]
pub struct JobLocation {
    /// As far as is known: older versions saved no progress of unfinished ones.
    pub never_opened: bool,
    pub id: String,
    pub generation: u64,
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
    pub generation: u64,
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
    /// Protected files; see `ResumeFile::protected`.
    pub kept: Vec<usize>,
    /// The pieces it had. Empty when an unfinished torrent was not opened since
    /// the start, so nobody knows; `None` when it has to be complete.
    pub had: Option<Vec<bool>>,
    /// Keep the plan until the old files are dealt with: the job cannot be
    /// removed or moved again before that.
    _held: std::sync::Arc<()>,
}

/// A removal after the torrent left the list; `finish` deletes its files.
#[derive(Debug)]
#[must_use]
pub struct Removal {
    problem: Option<EngineError>,
    data: Option<DataDelete>,
}

/// All a delete needs to know, so that it runs without the engine. While it
/// lives, no torrent is opened over these files.
#[derive(Debug)]
struct DataDelete {
    base: String,
    folder: String,
    flat: bool,
    /// Name and ticked, per file; `None` when unknown.
    entries: Option<Vec<(String, bool)>>,
    torrent: Vec<u8>,
    /// Where the other torrents have their files; `None` when unknown.
    others: Vec<(std::path::PathBuf, Option<Vec<String>>)>,
    open: bool,
    kept: Vec<(usize, u64)>,
    progress: Vec<u64>,
    completed: bool,
    hold: Option<Hold>,
    check: Option<Check>,
    marks: Option<FileMarks>,
    /// Open in a backend that keeps no marks.
    unmarked: bool,
    /// From here on the app writes to none of the files.
    removed: SystemTime,
    seen: Option<Arc<std::sync::OnceLock<SeenFiles>>>,
    library: LibraryFolders,
    _held: Arc<()>,
}

/// The files a removed torrent had, by name.
type SeenFiles = HashMap<String, Stamp>;

/// Files looked at within this time after the removal are the torrent's.
const LOOK_SOON: std::time::Duration = std::time::Duration::from_secs(2);

/// Which of `names` are in `dir`. After a drive took its time, one that was
/// changed since the removal can be anyone's. Blocks on the disk.
fn look_at_files(dir: &std::path::Path, names: &[String], removed: SystemTime) -> SeenFiles {
    let look = |name: &String| {
        let path = dir.join(name);
        crate::reattach::wait_for_drive(&path);
        let stamp = match Stamp::of(&path) {
            Ok(stamp) => stamp,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) => {
                log::warn!("engine: cannot identify {}: {e}", path.display());
                return None;
            }
        };
        let soon = removed.elapsed().is_ok_and(|passed| passed <= LOOK_SOON);
        (soon || stamp.changed <= removed).then(|| (name.clone(), stamp))
    };
    names.iter().filter_map(look).collect()
}

impl Removal {
    /// Note which files the torrents have now, so that `finish` leaves what
    /// comes in their place while an earlier delete takes its time. Returns at
    /// once: a thread per save folder asks the disk.
    pub fn note_files(removals: &mut [Removal]) {
        let mut folders: HashMap<String, Vec<_>> = HashMap::new();
        for data in removals.iter_mut().filter_map(|r| r.data.as_mut()) {
            let seen = data.seen.insert(Arc::default()).clone();
            let look = (data.dir(), data.names(), data.removed);
            let folder = folders.entry(data.base.clone()).or_default();
            folder.push((look, seen));
        }
        for (base, looks) in folders {
            let slots: Vec<_> = looks.iter().map(|(_, seen)| seen.clone()).collect();
            let thread = std::thread::Builder::new().spawn(move || {
                for ((dir, names, removed), seen) in looks {
                    let _ = seen.set(look_at_files(&dir, &names, removed));
                }
            });
            if let Err(e) = thread {
                log::error!("engine: cannot look at the files in {base}: {e}");
                for seen in slots {
                    let _ = seen.set(SeenFiles::new());
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn files_noted(&self) -> bool {
        let seen = self.data.as_ref().and_then(|d| d.seen.as_ref());
        seen.is_none_or(|s| s.get().is_some())
    }

    pub fn deletes_files(&self) -> bool {
        self.data.is_some()
    }

    /// Delete the files, if that was asked. This blocks for as long as the
    /// drive does: call it with no lock held.
    pub fn finish(self) -> Result<Option<String>, EngineError> {
        let deleted = self.data.map_or(Ok(None), |data| data.run());
        match self.problem {
            Some(problem) => {
                if let Err(e) = deleted {
                    log::error!("engine: cannot delete the files of a removed torrent: {e}");
                }
                Err(problem)
            }
            None => deleted,
        }
    }
}

/// Whole seconds since `last`, which moves on by just those: the rest counts
/// next time. Rounds take a little over a second, so dropping it would lose
/// time all along. Starts `last` at `now`.
pub fn whole_secs_since(last: &mut Option<Instant>, now: Instant) -> u64 {
    let from = *last.get_or_insert(now);
    let secs = now.saturating_duration_since(from).as_secs();
    *last = Some(from + std::time::Duration::from_secs(secs));
    secs
}

// Gaps past this are treated as sleep/resume and not counted as active time.
const MAX_TICK_GAP_SECS: u64 = 10;

/// A crash loses the pieces of at most this many ticks (about a second each).
const SAVE_PIECES_TICKS: u64 = 10;

impl<B: Backend> Engine<B> {
    pub fn new(backend: B, store: Store, caps: EngineCaps) -> Self {
        Self {
            backend,
            store,
            caps: caps.clamped(),
            jobs: HashMap::new(),
            pending_only: HashMap::new(),
            pending_priorities: HashMap::new(),
            unchosen: HashSet::new(),
            chosen: HashSet::new(),
            metered_hold: false,
            metered_allowed: HashSet::new(),
            order: Vec::new(),
            share_ratio: 0.0,
            seed_time_secs: 0,
            seed_remove: false,
            stall_after: crate::quiet::QuietPrefs::default().stall_secs(),
            smart_queue: false,
            last_tick: None,
            limits: HashMap::new(),
            sequential: HashMap::new(),
            forced: HashSet::new(),
            disk_block: None,
            completions: Vec::new(),
            removed_ids: Vec::new(),
            completions_sent: HashSet::new(),
            moving: HashSet::new(),
            moves: HashMap::new(),
            applied_limits: HashMap::new(),
            busy: Arc::default(),
            generations: 0,
            checker: Checker::default(),
            ticks: 0,
            deleting: Vec::new(),
            alias_looks: HashMap::new(),
            network_gate: Arc::new(AtomicBool::new(true)),
            vpn_paused: Vec::new(),
        }
    }

    /// Use `gate` as the network gate (`true` = open). The caller flips it;
    /// call `pause_for_vpn` / `resume_after_vpn` on the transitions.
    pub fn set_network_gate(&mut self, gate: Arc<AtomicBool>) {
        self.network_gate = gate;
    }

    fn network_open(&self) -> bool {
        self.network_gate.load(Ordering::SeqCst)
    }

    /// Pause every running, queued or seeding job and remember which ones, so
    /// `resume_after_vpn` can bring back exactly those, also after a restart.
    /// Returns how many were paused. Checking jobs only read local files and
    /// are held by the gate once the check ends, so they are not touched. A
    /// job that fails to stop stays listed and is tried again on every tick
    /// while the gate is closed. Force-started jobs stay force-started.
    pub fn pause_for_vpn(&mut self) -> usize {
        let ids: Vec<String> = self
            .order
            .iter()
            .filter(|id| {
                let allowed = self.network_open() && self.metered_allowed.contains(*id);
                !allowed
                    && self.jobs.get(*id).is_some_and(|j| {
                        matches!(
                            j.state,
                            JobState::Active | JobState::Queued | JobState::Done
                        )
                    })
            })
            .cloned()
            .collect();
        // Written first: a crash in the middle must not strand a paused job.
        // Resuming only touches jobs that are paused, so extra ids are fine.
        let mut listed = self.vpn_paused.clone();
        listed.extend(
            ids.iter()
                .filter(|id| !self.vpn_paused.contains(id))
                .cloned(),
        );
        self.vpn_paused = listed;
        self.save_vpn_paused();
        let mut count = 0;
        for id in ids {
            match self.stop_for_vpn(&id) {
                Ok(()) => count += 1,
                Err(e) => log::error!("engine: cannot pause {id} for the VPN: {e}"),
            }
        }
        count
    }

    /// `pause` for the kill switch: the backend is stopped before anything is
    /// written, so a failing disk cannot keep a torrent running.
    fn stop_for_vpn(&mut self, id: &str) -> Result<(), EngineError> {
        let Some(job) = self.jobs.get(id) else {
            return Ok(());
        };
        let (state, handle) = (job.state, job.handle.clone());
        match state {
            JobState::Active | JobState::Done => {
                if let Some(handle) = &handle {
                    self.stop_torrent(id, handle, B::pause_torrent)?;
                }
            }
            JobState::Queued => {}
            _ => return Ok(()),
        }
        if let Some(job) = self.jobs.get_mut(id) {
            job.state = JobState::Paused;
        }
        if let Some(job) = self.jobs.get(id) {
            if let Err(e) = self.save_job_resume(id, job) {
                log::error!("engine: cannot save {id}, paused for the VPN: {e}");
            }
        }
        Ok(())
    }

    fn unlist_vpn(&mut self, id: &str) -> bool {
        let before = self.vpn_paused.len();
        self.vpn_paused.retain(|known| known != id);
        let listed = self.vpn_paused.len() != before;
        if listed {
            self.save_vpn_paused();
        }
        listed
    }

    /// Resume the jobs `pause_for_vpn` paused (not ones the user paused, or
    /// ones the user resumed or removed since). Does nothing while the gate
    /// is still closed. Jobs being moved or held stay on the list. Returns
    /// how many were resumed.
    pub fn resume_after_vpn(&mut self) -> usize {
        if !self.network_open() || self.metered_hold {
            return 0;
        }
        let mut count = 0;
        let mut kept = Vec::new();
        for id in std::mem::take(&mut self.vpn_paused) {
            let paused = |e: &Self| e.jobs.get(&id).is_some_and(|j| j.state == JobState::Paused);
            if !paused(self) {
                continue;
            }
            match self.resume(&id) {
                Ok(()) if paused(self) => kept.push(id),
                Ok(()) => count += 1,
                Err(e) => {
                    log::error!("engine: cannot resume {id} after the VPN: {e}");
                    kept.push(id);
                }
            }
        }
        self.vpn_paused = kept;
        self.save_vpn_paused();
        // Jobs added while the gate was closed are still waiting.
        self.admit();
        count
    }

    /// Pause for a metered network, or bring back what that paused. Jobs the
    /// user paused stay paused.
    pub fn set_metered_hold(&mut self, hold: bool) {
        if hold == self.metered_hold {
            return;
        }
        self.metered_hold = hold;
        self.metered_allowed.clear();
        if hold {
            self.pause_for_vpn();
        } else {
            self.resume_after_vpn();
        }
    }

    pub fn metered_hold(&self) -> bool {
        self.metered_hold
    }

    /// The user started this one, so it runs although the network is metered.
    pub fn allow_on_metered(&mut self, id: &str) {
        if self.metered_hold {
            self.metered_allowed.insert(id.to_owned());
        }
    }

    /// Whatever started since the hold began (a new add, a finished check).
    fn keep_metered_hold(&mut self) {
        if !self.metered_hold {
            return;
        }
        let late = |job: &JobEntry<B::Handle>| {
            matches!(
                job.state,
                JobState::Active | JobState::Queued | JobState::Done
            )
        };
        let waiting = self
            .jobs
            .iter()
            .any(|(id, job)| late(job) && !self.metered_allowed.contains(id));
        if waiting {
            self.pause_for_vpn();
        }
    }

    fn save_vpn_paused(&self) {
        if let Err(e) = self.store.save_vpn_paused(&self.vpn_paused) {
            log::error!("engine: cannot save the jobs paused for the VPN: {e}");
        }
    }

    fn new_disk_state(&mut self) -> DiskState {
        self.generations += 1;
        DiskState {
            generation: self.generations,
            ..DiskState::default()
        }
    }

    /// The one test for "may be opened by the queue".
    fn may_start(&self, id: &str) -> bool {
        self.network_open()
            && (!self.metered_hold || self.metered_allowed.contains(id))
            && !self.moving.contains(id)
            && self.jobs.get(id).is_some_and(|j| {
                j.state == JobState::Queued && j.disk.hold.is_none() && !j.disk.unchecked
            })
    }

    fn is_held(&self, id: &str) -> bool {
        self.jobs.get(id).is_some_and(|j| j.disk.hold.is_some())
    }

    pub fn set_check_probe(&mut self, probe: crate::presence::Probe) {
        self.checker.set_probe(probe);
    }

    /// The job's `.torrent`, or the metadata saved for its magnet.
    pub(crate) fn torrent_of(&self, id: &str) -> Option<Vec<u8>> {
        self.backend
            .source_data(id)
            .and_then(|raw| match crate::peersession::decode_source(&raw) {
                Ok(crate::peersession::Source::TorrentBytes { bytes }) => Some(bytes),
                _ => None,
            })
            .or_else(|| {
                // The backend may know more than was saved (v2 piece layers).
                let saved = self.jobs.get(id)?.disk.metadata.as_ref()?;
                let now = self.backend.resolved_torrent_bytes(id);
                Some(now.unwrap_or_else(|| saved.clone()))
            })
    }

    /// Size and progress of a job that is not open, from what was saved.
    fn restore_stats(&mut self, id: &str) {
        let Some(Ok((_, files))) = self
            .torrent_of(id)
            .map(|torrent| crate::reattach::torrent_files(&torrent))
        else {
            return;
        };
        let selected = self.selection(id);
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        let wanted =
            |i: usize| !files[i].padding && selected.as_ref().is_none_or(|s| s.contains(&i));
        // Saved before progress was kept. One byte each: another file may have
        // been ticked since it finished, so an absent file is missing and a
        // short one is continued.
        if job.restored && job.completed_at.is_some() && job.disk.guess.is_empty() {
            let guess = |i: usize| if wanted(i) { files[i].len.min(1) } else { 0 };
            job.disk.guess = (0..files.len()).map(guess).collect();
        }
        let (mut size, mut here) = (0, 0);
        for (i, file) in files.iter().enumerate().filter(|(i, _)| wanted(*i)) {
            size += file.len;
            here += job.disk.progress.get(i).map_or(0, |p| file.len.min(*p));
        }
        job.checking = false;
        job.stats.size_bytes = size;
        job.stats.downloaded_bytes = if job.finished_on_load { size } else { here };
    }

    fn restore_marks(&mut self, id: &str, mut marks: Option<FileMarks>) {
        if let Some(marks) = &mut marks {
            let torrent = self.torrent_of(id).unwrap_or_default();
            let files = crate::reattach::torrent_files(&torrent).map_or(Vec::new(), |(_, f)| f);
            let progress = &self.jobs[id].disk.progress;
            marks.not_done(|i| {
                let had = progress.get(i).copied().unwrap_or(0);
                files.get(i).is_some_and(|f| had < f.len)
            });
        }
        self.backend.set_file_marks(id, marks);
    }

    fn file_check(&self, id: &str) -> Option<Check> {
        let job = self.jobs.get(id)?;
        let disk = &job.disk;
        let progress = if disk.progress.is_empty() {
            &disk.guess
        } else {
            &disk.progress
        };
        Some(Check {
            id: id.to_owned(),
            generation: job.disk.generation,
            root: self.content_dir(id),
            selected: self.selection(id),
            torrent: self.torrent_of(id)?,
            progress: with_protected(progress.clone(), &job.disk.protected),
            kept: job.disk.protected.iter().map(|(i, _)| *i).collect(),
        })
    }

    fn submit_check(&mut self, id: &str) {
        let Some(job) = self.jobs.get(id) else {
            return;
        };
        if job.disk.hold.as_ref().is_some_and(|h| h.bring_back) {
            return;
        }
        let held = job.disk.hold.is_some();
        let Some(check) = self
            .file_check(id)
            .filter(|c| held || c.progress.iter().any(|p| *p > 0))
        else {
            return;
        };
        let sent = self.checker.submit(check);
        if let Some(job) = self.jobs.get_mut(id) {
            job.disk.unchecked = job.disk.hold.is_none();
            job.disk.resend = !sent;
        }
    }

    /// The files may have gone since the check at startup.
    fn check_before_open(&mut self, id: &str) {
        if self.jobs.get(id).is_some_and(|j| j.handle.is_none()) {
            self.submit_check(id);
        }
    }

    /// librqbit ignores a resume sent while it is still checking, so a
    /// reattached torrent is started here, after its check.
    fn start_when_checked(&mut self, id: &str, handle: &B::Handle) {
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        if !job.disk.start_when_checked || self.backend.is_checking(handle) {
            return;
        }
        // Kept for later: the gate may be closed (VPN down).
        let metered = self.metered_hold && !self.metered_allowed.contains(id);
        if !self.network_gate.load(Ordering::SeqCst) || metered {
            return;
        }
        job.disk.start_when_checked = false;
        if matches!(job.state, JobState::Active | JobState::Done) {
            self.applied_limits.remove(id);
            if let Err(e) = self.backend.resume_torrent(handle) {
                job.state = JobState::Error;
                job.error = Some(e.to_string());
            }
        }
    }

    fn save_new_progress(&mut self, id: &str) {
        let Some(job) = self.jobs.get(id) else {
            return;
        };
        if job.disk.progress == job.disk.saved {
            return;
        }
        let progress = job.disk.progress.clone();
        match self.save_job_resume(id, job) {
            Ok(()) => {
                if let Some(job) = self.jobs.get_mut(id) {
                    job.disk.saved = progress;
                }
            }
            Err(e) => log::error!("engine: cannot save the progress of {id}: {e}"),
        }
    }

    /// Apply the finished file checks together, in queue order.
    fn apply_checks(&mut self) {
        let mut done = self.checker.drain();
        if done.is_empty() {
            return;
        }
        let places: HashMap<&str, usize> = self.order.iter().map(String::as_str).zip(0..).collect();
        done.sort_by_key(|(check, _)| places.get(check.id.as_str()).copied());
        let busy = self.busy.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (check, found) in done {
            let id = check.id.as_str();
            let Some(job) = self.jobs.get(id) else {
                continue;
            };
            if job.handle.is_some() || busy.as_deref() == Some(id) {
                continue;
            }
            if job.disk.generation != check.generation
                || self.content_dir(id) != check.root
                || self.selection(id) != check.selected
            {
                self.submit_check(id);
                continue;
            }
            let Some(job) = self.jobs.get_mut(id) else {
                continue;
            };
            job.disk.unchecked = false;
            let was_held = job.disk.hold.is_some();
            // Only taken for finished, and the files say otherwise.
            if found.short && job.finished_on_load && job.disk.progress.is_empty() {
                job.finished_on_load = false;
                job.stats.downloaded_bytes = 0;
            }
            // `None`: the torrent could not be read, so nothing is known.
            if let Some(expected) = found.expected {
                job.disk.hold = (!found.missing.is_empty()).then_some(Hold {
                    missing: found.missing,
                    expected,
                    bring_back: false,
                });
            }
            if was_held != job.disk.hold.is_some() {
                let job = &self.jobs[id];
                if let Err(e) = self.save_job_resume(id, job) {
                    log::error!("engine: cannot save the file status of {id}: {e}");
                }
            }
        }
        self.admit();
    }

    pub fn has_job(&self, id: &str) -> bool {
        self.jobs.contains_key(id)
    }

    /// Changes when the torrent is removed and added again; `None` when it is
    /// not in the list.
    pub fn generation(&self, id: &str) -> Option<u64> {
        self.jobs.get(id).map(|j| j.disk.generation)
    }

    /// Before acting on a torrent that was chosen earlier: removed and added
    /// again it has the same id, but can have its files somewhere else.
    pub fn ensure_same(&self, id: &str, generation: u64) -> Result<(), EngineError> {
        let job = self.jobs.get(id);
        let job = job.ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        if job.disk.generation == generation {
            return Ok(());
        }
        Err(EngineError::Refused(format!(
            "\"{}\" was removed and added again in the meantime, so it was left alone",
            job.name
        )))
    }

    pub fn is_missing_files(&self, id: &str) -> bool {
        self.is_held(id)
    }

    /// Set location, Move and Force recheck do not work on a held torrent.
    pub fn ensure_not_held(&self, id: &str) -> Result<(), EngineError> {
        if self.jobs.get(id).is_some_and(|j| j.disk.unchecked) {
            return Err(EngineError::Refused(
                "still checking its files; try again in a moment".to_owned(),
            ));
        }
        if self.is_held(id) {
            return Err(EngineError::Refused(
                "the files are missing; use Locate files… or Download again".to_owned(),
            ));
        }
        Ok(())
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

    /// Flag downloads that get no data for this many seconds (0 = never).
    pub fn set_stall_after(&mut self, secs: u64) {
        self.stall_after = secs;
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

    /// Download slots in use. With the smart queue on, a stalled download
    /// gives its slot away, though never more than `max_active` of them do:
    /// a queue of dead torrents must not all end up running.
    fn active_count(&self) -> usize {
        let (mut running, mut stalled) = (0, 0);
        for (id, job) in &self.jobs {
            if job.state == JobState::Active && !self.forced.contains(id) {
                running += 1;
                stalled += usize::from(self.is_stalled(job));
            }
        }
        if self.smart_queue {
            running - stalled.min(self.caps.max_active as usize)
        } else {
            running
        }
    }

    fn is_stalled(&self, job: &JobEntry<B::Handle>) -> bool {
        job.state == JobState::Active
            && !job.checking
            && self.stall_after > 0
            && job.idle_secs >= self.stall_after
    }

    /// The queue in the order it is served: by priority, then by hand.
    fn ranked(&self) -> Vec<String> {
        let mut ids = self.order.clone();
        ids.sort_by_key(|id| Reverse(self.priority(id)));
        ids
    }

    /// The piece order chosen for this torrent, if any.
    pub fn sequential(&self, id: &str) -> Option<bool> {
        self.sequential.get(id).copied()
    }

    pub fn priority(&self, id: &str) -> Priority {
        self.jobs.get(id).map(|j| j.priority).unwrap_or_default()
    }

    /// Running downloads are not interrupted: it counts for the next free slot.
    pub fn set_priority(&mut self, id: &str, priority: Priority) -> Result<(), EngineError> {
        let job = self
            .jobs
            .get_mut(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        job.priority = priority;
        self.save_job_resume(id, &self.jobs[id])?;
        self.admit();
        Ok(())
    }

    pub fn set_smart_queue(&mut self, on: bool) {
        if self.smart_queue == on {
            return;
        }
        self.smart_queue = on;
        if on {
            self.admit();
        } else {
            self.return_borrowed();
        }
    }

    /// Back within the limit, when a stalled download recovered and another
    /// has its slot: the one served last waits again.
    fn return_borrowed(&mut self) {
        let max = self.caps.max_active as usize;
        // A finished torrent being opened again only seeds after its check.
        let seeding = |job: &&JobEntry<B::Handle>| {
            job.state == JobState::Active && job.checking && job.completed_at.is_some()
        };
        for id in self.ranked().into_iter().rev() {
            let reopening = self.jobs.values().filter(seeding).count();
            if self.active_count().saturating_sub(reopening) <= max {
                break;
            }
            let Some(job) = self.jobs.get(&id) else {
                continue;
            };
            if self.forced.contains(&id)
                || job.state != JobState::Active
                || job.checking
                || (self.smart_queue && self.is_stalled(job))
            {
                continue;
            }
            let Some(handle) = job.handle.clone() else {
                continue;
            };
            match self.stop_torrent(&id, &handle, B::pause_torrent) {
                Ok(()) => {
                    if let Some(job) = self.jobs.get_mut(&id) {
                        job.state = JobState::Queued;
                        job.idle_secs = 0;
                    }
                }
                Err(e) => log::warn!("engine: cannot queue {id} again: {e}"),
            }
        }
    }

    /// Add to each torrent's activity what changed since the last look.
    fn note_activity(&mut self) {
        use crate::activity::{record, Kind, Now};
        let at = now_unix();
        let mut changed = Vec::new();
        // Why the app paused the jobs on its list.
        let waiting = if self.network_open() && self.metered_hold {
            METERED_WAITING
        } else {
            VPN_WAITING
        };
        for id in self.order.clone() {
            let vpn = self.vpn_paused.contains(&id);
            let Some(job) = self.jobs.get_mut(&id) else {
                continue;
            };
            let plain = |kind| Some((kind, String::new()));
            let state = if job.disk.hold.is_some() {
                plain(Kind::Missing)
            } else {
                match job.state {
                    _ if job.disk.unchecked && job.state != JobState::Paused => {
                        plain(Kind::Checking)
                    }
                    JobState::Active if job.checking => plain(Kind::Checking),
                    // All there: it is about to be called seeding.
                    JobState::Active if job.is_complete() => None,
                    JobState::Active => plain(Kind::Downloading),
                    JobState::Queued => plain(Kind::Queued),
                    JobState::Checking => plain(Kind::Checking),
                    JobState::Paused if vpn => Some((Kind::Paused, waiting.to_owned())),
                    JobState::Paused => plain(Kind::Paused),
                    JobState::Done => plain(Kind::Seeding),
                    JobState::Missing | JobState::PartlyMissing => plain(Kind::Missing),
                    JobState::Error => Some((Kind::Error, job.error.clone().unwrap_or_default())),
                }
            };
            let now = Now {
                at,
                added_at: job.added_at,
                completed_at: job.completed_at,
                state,
            };
            if record(&mut job.activity, now) {
                changed.push(id);
            }
        }
        for id in changed {
            if let Err(e) = self.save_job_resume(&id, &self.jobs[&id]) {
                log::warn!("engine: cannot save the activity of {id}: {e}");
            }
        }
    }

    /// Trackers of `offered` this torrent does not use yet. Empty for a
    /// private torrent, whose tracker list is left alone.
    pub fn new_trackers(&self, id: &str, offered: &[String]) -> Vec<String> {
        let Some(job) = self.jobs.get(id) else {
            return Vec::new();
        };
        // A magnet added since the start has its metadata only in the backend.
        let torrent = self.torrent_of(id);
        let torrent = torrent.or_else(|| self.backend.resolved_torrent_bytes(id));
        if torrent.is_some_and(|t| crate::peersession::torrent_is_private(&t)) {
            return Vec::new();
        }
        let mut known: HashSet<String> = self.backend.known_trackers(id).into_iter().collect();
        known.extend(job.extra_trackers.iter().cloned());
        offered
            .iter()
            .map(|url| url.trim().to_owned())
            .filter(|url| {
                ["http://", "https://", "udp://"]
                    .iter()
                    .any(|scheme| url.starts_with(scheme))
            })
            .filter(|url| known.insert(url.clone()))
            .collect()
    }

    /// Add trackers to a torrent that is already listed. An open one is opened
    /// again so they are used now. Returns how many were new.
    pub fn add_trackers(&mut self, id: &str, offered: &[String]) -> Result<usize, EngineError> {
        if !self.jobs.contains_key(id) {
            return Err(EngineError::UnknownId(id.to_owned()));
        }
        let new = self.new_trackers(id, offered);
        if new.is_empty() {
            return Ok(0);
        }
        let added = new.len();
        let job = self.jobs.get_mut(id).expect("checked above");
        job.extra_trackers.extend(new);
        let extra = job.extra_trackers.clone();
        self.backend.set_extra_trackers(id, &extra);
        self.save_job_resume(id, &self.jobs[id])?;
        self.reopen(id)?;
        Ok(added)
    }

    /// Close and open a torrent in place. One that is being checked, moved or
    /// held is left: it reads its trackers the next time it opens.
    fn reopen(&mut self, id: &str) -> Result<(), EngineError> {
        if self.moving.contains(id) || self.is_held(id) || !self.network_open() {
            return Ok(());
        }
        let Some(job) = self.jobs.get(id) else {
            return Ok(());
        };
        let state = job.state;
        let Some(handle) = job.handle.clone() else {
            return Ok(());
        };
        // One in error stays stopped until the user resumes it.
        if job.checking || job.disk.start_when_checked || state == JobState::Error {
            return Ok(());
        }
        // These go with the handle: keep them for the next open.
        let selected = self.selection(id);
        let priorities = self.backend.current_priorities(&handle);
        let metadata = self.backend.resolved_torrent_bytes(id);
        self.stop_torrent(id, &handle, B::remove_torrent)?;
        if let Some(selected) = selected {
            self.pending_only
                .insert(id.to_owned(), selected.into_iter().collect());
        }
        if let Some(priorities) = priorities {
            self.pending_priorities.insert(id.to_owned(), priorities);
        }
        self.applied_limits.remove(id);
        if let Some(job) = self.jobs.get_mut(id) {
            job.handle = None;
            job.restored = true;
            // A magnet added since the start has none saved yet, and would
            // be sent to the file check instead of being opened.
            job.disk.metadata = job.disk.metadata.take().or(metadata);
            job.last_uploaded = 0;
            if state != JobState::Paused {
                job.state = JobState::Queued;
            }
        }
        // It was running, so it keeps its slot.
        if matches!(state, JobState::Active | JobState::Done) {
            match self.admit_one(id, None) {
                Ok(()) | Err(EngineError::NotReady(_)) => {}
                Err(e) => return Err(e),
            }
        }
        self.rebalance();
        Ok(())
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

    /// Leave out what the settings say, once the file list of a torrent that
    /// nobody chose files for is known.
    fn apply_file_skip(&mut self, id: &str, files: Option<&[ListedFile]>) {
        if !self.unchosen.contains(id) {
            return;
        }
        let Ok(settings) = self.store.load_settings() else {
            return;
        };
        if !settings.file_skip.is_active() {
            self.unchosen.remove(id);
            return;
        }
        let Some(files) = files else {
            return;
        };
        self.unchosen.remove(id);
        if let Some(only) = settings.file_skip.selection(files) {
            self.pending_only.entry(id.to_owned()).or_insert(only);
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

    /// A magnet saved without its metadata could not have its files checked at
    /// startup. Now that they are known: `true` while that check runs.
    fn check_new_metadata(&mut self, id: &str) -> bool {
        if !self.jobs.get(id).is_some_and(|j| j.restored) || self.torrent_of(id).is_some() {
            return false;
        }
        let Some(torrent) = self.backend.resolved_torrent_bytes(id) else {
            return false;
        };
        if let Some(job) = self.jobs.get_mut(id) {
            job.disk.metadata = Some(torrent);
        }
        self.restore_stats(id);
        self.submit_check(id);
        !self.may_start(id)
    }

    fn admit_one(&mut self, id: &str, cached: Option<ResumeFile>) -> Result<(), EngineError> {
        if !self.may_start(id) {
            return Err(EngineError::NotReady(id.to_owned()));
        }
        if let Some(handle) = self.jobs.get(id).and_then(|j| j.handle.clone()) {
            self.resume_handle(id, &handle)?;
            let job = self.jobs.get_mut(id).expect("checked above");
            job.state = JobState::Active;
            job.idle_secs = 0;
            job.error = None;
            return Ok(());
        }
        let resume = match cached {
            Some(r) => Some(r),
            None => self.resume_for(id)?,
        };
        if self.check_new_metadata(id) {
            return Err(EngineError::NotReady(id.to_owned()));
        }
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
        if self.delete_in_the_way(id, self.content_dir(id)) != Some(false) {
            return Err(EngineError::NotReady(id.to_owned()));
        }
        // A folder or file of that name may be there already, as a link.
        if !self.jobs[id].restored {
            let dir = self.content_dir(id);
            let files = self.listed_files_for(id, &self.jobs[id]);
            let files = files.iter().flatten().map(|f| dir.join(&f.path)).collect();
            self.refuse_library_files(dir, files)?;
        }
        if let Some(dir) = resume.as_ref().and_then(|r| r.output_dir.clone()) {
            if !dir.is_empty() {
                self.backend.set_output_dir(id, dir);
            }
        }
        if self.unchosen.contains(id) {
            let files = self.incoming_files(id);
            self.apply_file_skip(id, files.as_deref());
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
                sequential: self.sequential.get(id).copied(),
            }
        };
        self.backend.configure_add(id, &spec);
        let overwrite = self.jobs.get(id).map(|job| job.overwrite).unwrap_or(false);
        self.backend.set_import_overwrite(id, overwrite);
        let kept = self
            .jobs
            .get(id)
            .is_some_and(|j| !j.disk.protected.is_empty());
        let handle = match &resume {
            _ if kept => self.open_kept(id)?,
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
            job.checking = true;
            job.finished_on_load = false;
            job.state = JobState::Active;
            job.idle_secs = 0;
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

    /// Reopen a located torrent that has files which are not verified yet. Only
    /// verifying them ends their protection: when one is not there now, nothing
    /// is opened and the torrent is held until it is back or the user decides.
    fn open_kept(&mut self, id: &str) -> Result<B::Handle, EngineError> {
        use crate::guarded_storage::{expect_now, folder_id};
        let refused = EngineError::Refused;
        let check = self.file_check(id);
        let check = check.ok_or_else(|| EngineError::NotReady(id.to_owned()))?;
        let found = crate::presence::look(&check);
        if !found.missing.is_empty() {
            let job = self.jobs.get_mut(id).expect("checked above");
            job.disk.hold = Some(Hold {
                expected: found.expected.unwrap_or(found.missing.len()),
                missing: found.missing,
                bring_back: false,
            });
            self.save_job_resume(id, &self.jobs[id])?;
            self.ensure_not_held(id)?;
        }
        let (_, files) = crate::reattach::torrent_files(&check.torrent).map_err(refused)?;
        let mut plan = Vec::with_capacity(files.len());
        for (i, file) in files.iter().enumerate() {
            let keep = check.kept.contains(&i);
            let ticked = check.selected.as_ref().is_none_or(|s| s.contains(&i));
            let found = if file.padding {
                Ok(Expect::Padding)
            } else {
                expect_now(&check.root, &file.path, keep)
            };
            plan.push(match found {
                Ok(Expect::Absent) if keep => Err("is gone".to_owned()),
                Ok(Expect::Absent) if !ticked => Ok(Expect::Unwanted),
                found => found,
            });
            if let Some(Err(why)) = plan.last() {
                return Err(refused(format!("{}: {why}", file.path.display())));
            }
        }
        let plan: Vec<Expect> = plan.into_iter().flatten().collect();
        // A file that has grown has bytes no piece vouches for: with its own
        // length here it never counts as verified.
        let mut kept = self.jobs[id].disk.protected.clone();
        for (i, len) in &mut kept {
            if let (Some(Expect::Protected { len: now, .. }), Some(f)) =
                (plan.get(*i), files.get(*i))
            {
                *len = f.len.max(*now);
            }
        }
        self.set_protected(id, kept);
        let root_id = folder_id(&check.root).map_err(|e| refused(e.to_string()))?;
        let seen = KeptSeen::new(&check.root, &plan, |i| {
            let saved = check.progress.get(i).copied().unwrap_or(0);
            files[i].len > 0 && saved >= files[i].len
        });
        let before = self.jobs[id].disk.kept_seen.as_ref();
        let handle = if before.is_some_and(|before| seen.unchanged_since(before)) {
            self.backend
                .reopen_guarded(id, &check.root, root_id, plan)?
        } else {
            self.backend.add_guarded(id, &check.root, root_id, plan)?
        };
        let job = self.jobs.get_mut(id).expect("checked above");
        job.disk.start_when_checked = true;
        // Only now: the open dropped the list of pieces that was saved before.
        if job.disk.kept_seen.as_ref() != Some(&seen) {
            job.disk.kept_seen = Some(seen);
            self.save_job_resume(id, &self.jobs[id])
                .unwrap_or_else(|e| log::error!("engine: cannot save what is kept of {id}: {e}"));
        }
        Ok(handle)
    }

    /// A move takes no unticked files along: the kept ones stay where they were.
    fn forget_left_behind(&mut self, id: &str) {
        let Some(check) = self.file_check(id) else {
            return;
        };
        let files = crate::reattach::torrent_files(&check.torrent).map_or(Vec::new(), |(_, f)| f);
        let ticked = |i: usize| check.selected.as_ref().is_none_or(|s| s.contains(&i));
        let here = |i: usize| {
            let file = files.get(i);
            file.is_none_or(|f| check.root.join(&f.path).try_exists().unwrap_or(true))
        };
        if let Some(job) = self.jobs.get_mut(id) {
            job.disk.protected.retain(|(i, _)| ticked(*i) || here(*i));
        }
    }

    /// Until this is saved the longer list counts, which only keeps more.
    fn set_protected(&mut self, id: &str, left: Vec<(usize, u64)>) {
        let Some(job) = self.jobs.get_mut(id).filter(|j| j.disk.protected != left) else {
            return;
        };
        job.disk.protected = left;
        if let Err(e) = self.save_job_resume(id, &self.jobs[id]) {
            log::error!("engine: cannot save which files of {id} are kept: {e}");
        }
    }

    /// A piece cannot pass while a kept file in it differs. Once only such
    /// pieces are left, or nothing arrives for long, stop and say which file it
    /// is instead of trying for ever.
    fn stop_blocked(&mut self, id: &str, handle: &B::Handle, elapsed: u64, stats: &TorrentStats) {
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        if job.state != JobState::Active || job.disk.protected.is_empty() {
            return;
        }
        let mut differing = self.backend.differing(id);
        differing.retain(|(i, _)| job.disk.protected.iter().any(|(kept, _)| kept == i));
        if !differing.is_empty() {
            // A bad peer looks the same until the piece arrives from a good one.
            let have = self.backend.have_pieces(handle).map(|p| p.have);
            let have = have.unwrap_or_default();
            differing.retain(|(_, piece)| !have.get(*piece as usize).is_some_and(|h| *h));
        }
        if differing.is_empty() || stats.downloaded_bytes > job.stats.downloaded_bytes {
            job.disk.blocked_secs = 0;
            return;
        }
        job.disk.blocked_secs += elapsed;
        let waited = job.disk.blocked_secs;
        if waited < 30 {
            return;
        }
        let torrent = self.torrent_of(id).unwrap_or_default();
        let Ok((piece_len, files)) = crate::reattach::torrent_files(&torrent) else {
            return;
        };
        let pieces: HashSet<u64> = differing.iter().map(|(_, piece)| *piece).collect();
        let missing = stats.size_bytes.saturating_sub(stats.downloaded_bytes);
        if missing > pieces.len() as u64 * piece_len && waited < 600 {
            return;
        }
        let mut names: Vec<String> = differing
            .iter()
            .filter_map(|(i, _)| files.get(*i))
            .map(|f| f.path.display().to_string())
            .collect();
        names.dedup();
        let error = format!(
            "{} does not match what was downloaded and was kept; to replace it, move it away, \
             use Force recheck, then Download missing files",
            names.join(", ")
        );
        if let Err(e) = self.stop_torrent(id, handle, B::pause_torrent) {
            log::warn!("engine: cannot stop {id}: {e}");
        }
        if let Some(job) = self.jobs.get_mut(id) {
            job.disk.blocked_secs = 0;
            job.state = JobState::Error;
            job.error = Some(error);
        }
    }

    fn admit(&mut self) {
        // Forced jobs bypass both the queue limit and the disk guard: the
        // user asked for them explicitly.
        let forced: Vec<String> = self
            .order
            .iter()
            .filter(|id| self.forced.contains(*id) && self.may_start(id))
            .cloned()
            .collect();
        for id in forced {
            match self.admit_one(&id, None) {
                Ok(()) => {}
                Err(EngineError::NotReady(_)) => {}
                Err(_) if self.is_held(&id) => {}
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
        // Admitting does not change the ranking, so one pass serves all slots.
        for id in self.ranked() {
            if self.active_count() >= self.caps.max_active as usize {
                break;
            }
            if self.forced.contains(&id) || !self.may_start(&id) {
                continue;
            }
            match self.admit_one(&id, None) {
                Ok(()) | Err(EngineError::NotReady(_)) => {}
                Err(_) if self.is_held(&id) => {}
                Err(e) => {
                    log::error!("engine: cannot admit job {id}: {e}");
                    if let Some(job) = self.jobs.get_mut(&id) {
                        job.state = JobState::Error;
                        job.error = Some(e.to_string());
                    }
                }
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

    /// Call before an add whose files the user saw: the selection is theirs, and
    /// the "skip these files" settings leave it alone.
    pub fn files_chosen(&mut self, infohash: &str) {
        self.chosen.insert(infohash.to_owned());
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
        self.refuse_library(self.effective_output_dir(&output_dir))?;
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
        if !self.chosen.remove(&infohash) {
            self.unchosen.insert(infohash.clone());
            self.apply_file_skip(&infohash, files.as_deref());
        }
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
        self.store.forget_by_hand(&infohash);
        // Nothing is kept from an earlier job of the same torrent.
        self.backend.set_extra_trackers(&infohash, &[]);
        if !opts.limits.is_default() {
            self.limits.insert(infohash.clone(), opts.limits);
        }
        if let Some(sequential) = opts.sequential {
            self.sequential.insert(infohash.clone(), sequential);
        }
        self.order.push(infohash.clone());
        let disk = self.new_disk_state();
        self.jobs.insert(
            infohash,
            JobEntry {
                disk,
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
                checking: false,
                idle_secs: 0,
                priority: opts.priority,
                extra_trackers: Vec::new(),
                activity: Vec::new(),
                uploaded_total: 0,
                last_uploaded: 0,
                fetched_total: 0,
                last_fetched: 0,
                active_secs: 0,
                seeded_secs: 0,
                downloaded_session: 0,
                downloaded_total: 0,
                completed_at: None,
                finished_on_load: false,
                unhandled: None,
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
        self.refuse_library(self.effective_output_dir(&output_dir))?;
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
        self.store.forget_by_hand(&infohash);
        // Nothing is kept from an earlier job of the same torrent.
        self.backend.set_extra_trackers(&infohash, &[]);
        self.order.push(infohash.clone());
        let disk = self.new_disk_state();
        self.jobs.insert(
            infohash,
            JobEntry {
                disk,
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
                checking: false,
                idle_secs: 0,
                priority: Priority::Normal,
                extra_trackers: Vec::new(),
                activity: Vec::new(),
                uploaded_total: 0,
                last_uploaded: 0,
                fetched_total: 0,
                last_fetched: 0,
                active_secs: 0,
                seeded_secs: 0,
                downloaded_session: 0,
                downloaded_total: 0,
                completed_at: None,
                finished_on_load: false,
                unhandled: None,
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
                if job.state != JobState::Queued
                    || job.handle.is_some()
                    || job.disk.hold.is_some()
                    || job.disk.unchecked
                    || self.backend.resolved_torrent_bytes(id).is_some()
                {
                    return None;
                }
                Some((id.clone(), self.backend.source_data(id)?))
            })
            .collect()
    }

    /// Live per-file progress; the last known one while there is no checked handle.
    fn progress_of(&self, job: &JobEntry<B::Handle>) -> Vec<u64> {
        job.handle
            .as_ref()
            .map(|h| self.backend.snapshot(h))
            .filter(|s| !s.checking && !s.progress.is_empty())
            .map(|s| s.progress)
            .unwrap_or_else(|| job.disk.progress.clone())
    }

    fn save_job_resume(&self, id: &str, job: &JobEntry<B::Handle>) -> Result<(), EngineError> {
        let Some(file) = self.resume_file(id, job)? else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        if self.store.resume_is(id, &bytes) {
            return Ok(());
        }
        self.store.save_resume(id, &bytes)?;
        Ok(())
    }

    fn resume_file(
        &self,
        id: &str,
        job: &JobEntry<B::Handle>,
    ) -> Result<Option<ResumeFile>, EngineError> {
        let raw = match &job.handle {
            Some(handle) => Some(self.backend.resume_data(handle)),
            None => self.backend.source_data(id),
        };
        let paused = job.state == JobState::Paused;
        let assumed = paused && job.finished_on_load && job.disk.progress.is_empty();
        let backend = match &raw {
            Some(raw) => Some(serde_json::from_slice(raw)?),
            // A job restored without a handle: the source on disk is still the one.
            None => match self.resume_for(id) {
                Ok(Some(old)) => old.backend,
                _ => {
                    log::warn!("engine: job {id} was not saved: its source is unknown");
                    return Ok(None);
                }
            },
        };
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
            paused: job.disk.hold.is_some() || job.state == JobState::Paused,
            // Assumed from an older version's resume: stays unknown.
            finished: (!assumed).then(|| paused && job.is_complete()),
            only_files,
            file_priorities,
            limits: self.limits.get(id).copied().filter(|l| !l.is_default()),
            sequential: self.sequential.get(id).copied(),
            forced: job.disk.hold.is_none() && self.forced.contains(id),
            progress: self.progress_of(job),
            hold: job.disk.hold.as_ref().map(|hold| SavedHold {
                paused: job.state == JobState::Paused,
                forced: self.forced.contains(id),
                bring_back: hold.bring_back,
            }),
            protected: job.disk.protected.clone(),
            kept_seen: job.disk.kept_seen.clone(),
            unhandled: job.unhandled,
            marks: self.backend.file_marks(id),
            skip_files: self.unchosen.contains(id),
            priority: job.priority,
            extra_trackers: job.extra_trackers.clone(),
            activity: job.activity.clone(),
            // What the backend has now wins over what was loaded: a v2
            // magnet's piece layers arrive after its metadata.
            metadata: raw
                .as_deref()
                .and_then(|raw| self.magnet_metadata(id, raw))
                .or_else(|| job.disk.metadata.clone()),
            backend,
        };
        Ok(Some(file))
    }

    fn magnet_metadata(&self, id: &str, source: &[u8]) -> Option<Vec<u8>> {
        match crate::peersession::decode_source(source) {
            Ok(crate::peersession::Source::Magnet { .. }) => {
                self.backend.resolved_torrent_bytes(id)
            }
            _ => None,
        }
    }

    fn count_fetched(&mut self, id: &str) {
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        if let Some(handle) = &job.handle {
            let count = self.backend.stats(handle).fetched_bytes;
            job.add_fetched(count);
        }
    }

    /// The backend's count goes with a paused or removed torrent: read it first.
    fn stop_torrent(
        &mut self,
        id: &str,
        handle: &B::Handle,
        stop: fn(&mut B, &B::Handle) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        self.count_fetched(id);
        stop(&mut self.backend, handle)?;
        if let Some(job) = self.jobs.get_mut(id) {
            job.last_fetched = 0;
        }
        Ok(())
    }

    /// A resumed torrent has a new, unlimited limiter: the cap is set again.
    fn resume_handle(&mut self, id: &str, handle: &B::Handle) -> Result<(), EngineError> {
        self.applied_limits.remove(id);
        self.backend.resume_torrent(handle)
    }

    /// The user's pause. A job the VPN paused becomes the user's own, so the
    /// VPN does not bring it back.
    pub fn pause(&mut self, id: &str) -> Result<(), EngineError> {
        let was_forced = self.forced.remove(id);
        let (state, handle) = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            (job.state, job.handle.clone())
        };
        match state {
            JobState::Active | JobState::Done => {
                // Capture resume data while the handle is still live, then
                // persist the paused flag so a crash keeps the job paused.
                // Not while the VPN is away: then stopping comes first, so a
                // failing disk cannot keep the torrent running.
                if self.network_open() {
                    if let Some(job) = self.jobs.get(id) {
                        self.save_job_resume(id, job)?;
                    }
                }
                if let Some(handle) = &handle {
                    self.stop_torrent(id, handle, B::pause_torrent)?;
                }
                self.jobs.get_mut(id).expect("checked above").state = JobState::Paused;
                self.unlist_vpn(id);
                if let Some(job) = self.jobs.get(id) {
                    self.save_job_resume(id, job)?;
                }
                self.admit();
                Ok(())
            }
            JobState::Queued => {
                self.jobs.get_mut(id).expect("checked above").state = JobState::Paused;
                self.unlist_vpn(id);
                if let Some(job) = self.jobs.get(id) {
                    self.save_job_resume(id, job)?;
                }
                Ok(())
            }
            _ => {
                // Already paused by the VPN: record that it is no longer forced.
                if self.unlist_vpn(id) || was_forced {
                    if let Some(job) = self.jobs.get(id) {
                        if job.state == JobState::Paused {
                            self.save_job_resume(id, job)?;
                        }
                    }
                }
                Ok(())
            }
        }
    }

    pub fn resume(&mut self, id: &str) -> Result<(), EngineError> {
        if !self.jobs.contains_key(id) {
            return Err(EngineError::UnknownId(id.to_owned()));
        }
        if !self.network_open() {
            return Err(EngineError::NetworkDown);
        }
        // Files are being moved: the relocation re-admits the job itself.
        // A held job only comes back through Locate or Download again.
        if self.moving.contains(id) || self.is_held(id) {
            return Ok(());
        }
        if self.is_reseed(id) {
            return self.reseed(id);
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
            self.check_before_open(id);
            if let Some(job) = self.jobs.get(id) {
                self.save_job_resume(id, job)?;
            }
            self.admit();
        }
        Ok(())
    }

    /// A paused, finished torrent that is still open and checked. One that is
    /// not open goes through the file check and the queue like any other.
    fn is_reseed(&self, id: &str) -> bool {
        self.jobs.get(id).is_some_and(|j| {
            j.state == JobState::Paused
                && j.is_complete()
                && j.handle
                    .as_ref()
                    .is_some_and(|h| !self.backend.is_checking(h))
        })
    }

    /// Start such a torrent again. Seeding takes no download slot.
    fn reseed(&mut self, id: &str) -> Result<(), EngineError> {
        let handle = self.jobs[id].handle.clone().expect("a reseed");
        self.resume_handle(id, &handle)?;
        let job = self.jobs.get_mut(id).expect("a reseed");
        job.state = JobState::Done;
        job.error = None;
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
        }
        self.rebalance();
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
            self.save_job_resume(id, job)?;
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
        if !self.network_open() {
            return Err(EngineError::NetworkDown);
        }
        if self.is_held(id) {
            return Ok(());
        }
        if state == JobState::Paused && self.is_reseed(id) {
            return self.reseed(id);
        }
        match state {
            JobState::Queued | JobState::Paused | JobState::Error => {
                self.forced.insert(id.to_owned());
                if let Some(job) = self.jobs.get_mut(id) {
                    job.state = JobState::Queued;
                    job.error = None;
                }
                self.check_before_open(id);
                self.admit();
            }
            JobState::Active => {
                // Already running: just stop it counting against the limit.
                self.forced.insert(id.to_owned());
                self.admit();
            }
            _ => return Ok(()),
        }
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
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
                    if self.stop_torrent(&id, &handle, B::pause_torrent).is_ok() {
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
        // The neighbour of the same priority: the others are not in between.
        let priority = self.priority(id);
        let same = |other: &&String| self.priority(other) == priority;
        let target = if delta < 0 {
            self.order[..pos].iter().rposition(|o| same(&o))
        } else {
            let after = &self.order[pos + 1..];
            after.iter().position(|o| same(&o)).map(|i| pos + 1 + i)
        };
        if let Some(target) = target {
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

    /// Move `ids` before every other job of their priority, or behind them.
    /// Jobs of other priorities keep their places, and so does the order
    /// among `ids`.
    pub fn move_to_end(&mut self, ids: &[String], top: bool) -> Result<(), EngineError> {
        if let Some(unknown) = ids.iter().find(|id| !self.order.contains(id)) {
            return Err(EngineError::UnknownId(unknown.clone()));
        }
        for priority in Priority::ALL {
            let places: Vec<usize> = (0..self.order.len())
                .filter(|at| self.priority(&self.order[*at]) == priority)
                .collect();
            let all = places.iter().map(|at| self.order[*at].clone());
            let (moved, others): (Vec<String>, Vec<String>) = all.partition(|id| ids.contains(id));
            let (first, last) = if top {
                (moved, others)
            } else {
                (others, moved)
            };
            for (at, id) in places.into_iter().zip(first.into_iter().chain(last)) {
                self.order[at] = id;
            }
        }
        Ok(())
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

    /// Only the fields episode history needs for one job: content folder,
    /// stored completion time, done-ness, and relative file names. One map
    /// lookup and one backend file list, unlike `details` (which scans all
    /// jobs and gathers peers/trackers), so bulk removal stays linear.
    pub fn history_snapshot(&self, id: &str) -> Option<JobHistorySnapshot> {
        let job = self.jobs.get(id)?;
        let files = job
            .handle
            .as_ref()
            .and_then(|handle| self.backend.file_list(handle))
            .map(|list| list.into_iter().map(|f| f.path).collect())
            .unwrap_or_default();
        Some(JobHistorySnapshot {
            content_dir: self.content_dir(id),
            completed_at: job.completed_at,
            done: job.state == JobState::Done || job.completed_at.is_some(),
            files,
        })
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
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let handle = job.handle.clone();
        // Padding alone downloads nothing either.
        let wanted = |f: &ListedFile| only.contains(&f.index) && !is_padding_path(&f.path);
        let listed = self.listed_files_for(id, job);
        if listed.map_or(only.is_empty(), |files| !files.iter().any(wanted)) {
            return Err(EngineError::Backend("cannot exclude every file".to_owned()));
        }
        if let Some(handle) = handle {
            self.backend.set_only_files(&handle, &only);
        } else if let Some(job) = self.jobs.get_mut(id) {
            // Another selection may not be on disk: stop calling it finished.
            job.stats = TorrentStats::default();
            job.finished_on_load = false;
        }
        self.pending_only.insert(id.to_owned(), only);
        self.unchosen.remove(id);
        if self.jobs[id].handle.is_none() {
            self.restore_stats(id);
        }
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
        // A torrent not opened since the start (paused) has no handle, but its
        // saved metadata still names the files.
        let handle = job.handle.as_ref();
        let Some(files) = self.listed_files_for(id, job) else {
            return Ok(Vec::new());
        };
        let progress = match handle {
            Some(handle) => self.backend.file_progress(handle),
            None => job.disk.progress.clone(),
        };
        let complete = handle.is_none() && job.completed_at.is_some();
        let included: Option<HashSet<usize>> = self.pending_only.get(id).cloned().or_else(|| {
            self.backend
                .current_only(handle?)
                .map(|v| v.into_iter().collect())
        });
        Ok(files
            .into_iter()
            .map(|f| {
                let have = progress.get(f.index).copied().unwrap_or(0);
                let ticked = included.as_ref().is_none_or(|s| s.contains(&f.index));
                let p = if complete && ticked {
                    1.0
                } else if f.len == 0 {
                    0.0
                } else {
                    (have as f32 / f.len as f32).min(1.0)
                };
                FileInfo {
                    index: f.index,
                    name: f.path,
                    size: f.len,
                    progress: p,
                    included: ticked,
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
            activity: entry.activity.clone(),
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
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        // Also for a torrent that is not open: its saved metadata has the files.
        let count = self.listed_files_for(id, job).map_or(0, |v| v.len());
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
        }
        self.set_only_files(id, set)
    }

    /// The order chosen for the files, first to last.
    pub fn file_priorities(&self, id: &str) -> Result<Option<Vec<usize>>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let pending = self.pending_priorities.get(id).cloned();
        Ok(pending.or_else(|| {
            let handle = job.handle.as_ref()?;
            self.backend.current_priorities(handle)
        }))
    }

    /// Files that `order` leaves out go last, by name: a running torrent only asks
    /// for files in its order, so one ticked later would never arrive.
    pub fn set_file_priorities(
        &mut self,
        id: &str,
        mut order: Vec<usize>,
    ) -> Result<(), EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        let handle = job.handle.clone();
        let listed: HashSet<usize> = order.iter().copied().collect();
        let mut rest = self.listed_files_for(id, job).unwrap_or_default();
        rest.retain(|file| !listed.contains(&file.index));
        rest.sort_by(|a, b| a.path.cmp(&b.path));
        order.extend(rest.iter().map(|file| file.index));
        if let Some(handle) = handle {
            self.backend.set_file_priorities(&handle, &order);
        }
        self.pending_priorities.insert(id.to_owned(), order);
        if let Some(job) = self.jobs.get(id) {
            self.save_job_resume(id, job)?;
        }
        Ok(())
    }

    /// Remove a job. With `delete_data` only the torrent's own files go; the
    /// returned text says what stayed behind.
    pub fn remove(&mut self, id: &str, delete_data: bool) -> Result<Option<String>, EngineError> {
        self.remove_begin(id, delete_data)?.finish()
    }

    /// `remove` up to the deleting of the files, which is left to the caller.
    pub fn remove_begin(&mut self, id: &str, delete_data: bool) -> Result<Removal, EngineError> {
        self.ensure_not_moving(id)?;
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
        // A refused folder delete keeps the job: validate before the
        // backend handle goes away, so the remove can be retried.
        if delete_data && !flat && !Self::folder_is_removable(&folder) {
            return Err(EngineError::Backend(format!(
                "refusing to delete unsafe folder: {folder}"
            )));
        }
        let library = match &data_base {
            Some(base) => self.library_apart_from(content_dir(base, &folder).as_ref())?,
            None => LibraryFolders::default(),
        };
        self.count_fetched(id);
        // Before anything goes: what Locate needs to bring this one back.
        let by_hand = !self.in_episode_history(id);
        let not_kept = if by_hand && (delete_data || !self.has_data(id)) {
            None
        } else {
            self.keep_for_locate(id, by_hand).err()
        };
        // Read the file list while the handle is there.
        let mut data = data_base.map(|base| self.plan_delete(id, base, folder, flat));
        if let Some(data) = &mut data {
            data.library = library;
        }
        if let Some(handle) = self.jobs.get(id).and_then(|job| job.handle.clone()) {
            // Hard fail: the torrent may still be live in the backend, and
            // dropping our record would orphan it beyond our control.
            self.backend.remove_torrent(&handle)?;
            // Closing the files can have changed their times.
            if let Some(data) = &mut data {
                let marks = self.backend.file_marks(id);
                data.marks = marks.filter(|m| m.is_for(&data.dir()));
            }
        }
        // From here the backend copy is gone, so cleanup failures must never
        // strand the job: drop our record and report the problem instead.
        // Otherwise re-adding the same torrent fails as "already in list"
        // while deleting it again fails as "not in db".
        let mut problem: Option<EngineError> =
            not_kept.map(|e| EngineError::Refused(format!("Locate cannot bring it back: {e}")));
        if let Err(e) = self.store.remove_resume(id) {
            problem = Some(e.into());
        }
        self.jobs.remove(id);
        self.backend.set_file_marks(id, None);
        self.removed_ids.push(id.to_owned());
        self.completions_sent.remove(id);
        self.limits.remove(id);
        self.sequential.remove(id);
        self.applied_limits.remove(id);
        self.pending_only.remove(id);
        self.pending_priorities.remove(id);
        self.unchosen.remove(id);
        self.metered_allowed.remove(id);
        self.forced.remove(id);
        self.unlist_vpn(id);
        self.order.retain(|other| other != id);
        self.rebalance();
        if let Some(data) = &mut data {
            data.removed = SystemTime::now();
            let names = |list: &Vec<(String, bool)>| list.iter().map(|f| f.0.clone()).collect();
            let place = OtherFolder {
                id: id.to_owned(),
                name: "a removed torrent whose files are still being deleted".to_owned(),
                dir: content_dir(&data.base, &data.folder).into(),
                flat,
                files: data.entries.as_ref().map(names),
            };
            self.deleting.push(RunningDelete {
                held: Arc::downgrade(&data._held),
                place,
                real: None,
            });
        }
        Ok(Removal { problem, data })
    }

    /// Places where the files of a removed torrent are still being deleted.
    fn deleting(&self) -> impl Iterator<Item = &OtherFolder> {
        let running = self.deleting.iter().filter(|d| d.held.strong_count() > 0);
        running.map(|d| &d.place)
    }

    pub fn is_deleting(&self) -> bool {
        self.deleting().next().is_some()
    }

    /// Whether a delete still running could take files `id` would have at `dir`.
    /// `None`: not known yet, ask again.
    fn delete_in_the_way(&mut self, id: &str, dir: std::path::PathBuf) -> Option<bool> {
        let running: Vec<OtherFolder> = self.deleting().cloned().collect();
        if running.is_empty() {
            self.alias_looks.clear();
            return Some(false);
        }
        let Some(job) = self.jobs.get(id) else {
            return Some(false);
        };
        let files: Option<Vec<String>> = self
            .listed_files_for(id, job)
            .map(|list| list.into_iter().map(|f| f.path).collect());
        let place = OtherFolder {
            id: id.to_owned(),
            name: job.name.clone(),
            dir,
            flat: is_flat_layout(job.layout, &job.folder, files.as_ref().map(Vec::len)),
            files,
        };
        let names = place.files.as_deref().unwrap_or_default();
        if running.iter().any(|d| d.id == id)
            || folder_clash(&place.dir, place.flat, names, &running).is_some()
        {
            return Some(true);
        }
        let running = self.deleting.iter_mut();
        let running = running.filter(|d| d.held.strong_count() > 0);
        let running: Vec<&RealPlace> = running
            .map(|d| {
                &*d.real
                    .get_or_insert_with(|| RealPlace::ask(d.place.clone()))
            })
            .collect();
        if self.alias_looks.get(id).is_none_or(|l| l.place != place) {
            let asking = self.alias_looks.values().filter(|l| l.answer().is_none());
            if asking.count() >= 8 {
                return None;
            }
            self.alias_looks
                .insert(id.to_owned(), RealPlace::ask(place));
        }
        // Without an answer for its own folder it waits: that drive does not
        // work now anyway, and the folder could be the one being deleted.
        let mine = self.alias_looks[id].answer()??;
        let names = mine.files.as_deref().unwrap_or_default();
        let clash = |other: &OtherFolder| {
            // Its files on their own too: a folder in it can be a link.
            [mine.flat, true].iter().any(|flat| {
                folder_clash(&mine.dir, *flat, names, std::slice::from_ref(other)).is_some()
            })
        };
        let answers: Vec<_> = running.iter().map(|r| r.answer()).collect();
        if answers.iter().flatten().flatten().any(|o| clash(o)) {
            return Some(true);
        }
        answers.iter().all(Option::is_some).then_some(false)
    }

    /// Whether it is known by now if a running delete is in the way of a move.
    pub(crate) fn deletes_known(&mut self, id: &str, new_dir: &str) -> bool {
        let Some(job) = self.jobs.get(id) else {
            return true;
        };
        let dir = content_dir(new_dir, &job.folder).into();
        self.delete_in_the_way(id, dir).is_some()
    }

    /// File names a flat job owns for deletion. Works without an active
    /// handle by reading the remembered `.torrent` bytes. A job whose file
    /// list cannot be determined returns an error instead of claiming success.
    fn flat_entries(&self, id: &str) -> Result<Vec<(String, bool)>, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        // A magnet still without metadata has a handle but no list.
        let live = job
            .handle
            .as_ref()
            .and_then(|handle| Some((handle, self.backend.file_list(handle)?)));
        if let Some((handle, files)) = live {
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
        let bytes = bytes
            .ok_or_else(|| EngineError::Backend(format!("cannot determine the files of {id}")))?;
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

    fn plan_delete(&self, id: &str, base: String, folder: String, flat: bool) -> DataDelete {
        let job = &self.jobs[id];
        let live = job.handle.as_ref().map(|h| self.backend.snapshot(h));
        let live = live.filter(|s| !s.checking).map(|s| s.progress);
        let live = live.filter(|p| !p.is_empty());
        // Saved progress says nothing about a file that is still protected.
        let mut kept = job.disk.protected.clone();
        kept.retain(|(i, len)| {
            live.as_ref()
                .and_then(|p| p.get(*i))
                .is_none_or(|p| p < len)
        });
        let others = self.jobs.iter().filter(|(other, _)| *other != id);
        let others = others.map(|(other, job)| {
            let base = self.effective_output_dir(&job.output_dir);
            let files = self.flat_entries(other).ok();
            let files = files.map(|list| list.into_iter().map(|f| f.0).collect());
            (content_dir(&base, &job.folder).into(), files)
        });
        let dir = std::path::PathBuf::from(content_dir(&base, &folder));
        let marks = self.backend.file_marks(id).filter(|m| m.is_for(&dir));
        DataDelete {
            marks,
            unmarked: job.handle.is_some() && !self.backend.marks_files(),
            base,
            folder,
            flat,
            entries: self.flat_entries(id).ok(),
            torrent: self
                .torrent_of(id)
                .or_else(|| self.backend.resolved_torrent_bytes(id))
                .unwrap_or_default(),
            others: others.collect(),
            open: job.handle.is_some(),
            kept,
            progress: live.unwrap_or_else(|| job.disk.progress.clone()),
            completed: job.completed_at.is_some(),
            hold: job.disk.hold.clone(),
            check: self.file_check(id),
            removed: SystemTime::now(),
            seen: None,
            library: LibraryFolders::default(),
            _held: Arc::default(),
        }
    }
}

/// What a delete met and did not touch.
#[derive(Default)]
struct Left {
    links: bool,
    replaced: bool,
}

const REPLACED: &str = "Files that are not the ones the torrent had when it was removed";

impl DataDelete {
    fn dir(&self) -> std::path::PathBuf {
        content_dir(&self.base, &self.folder).into()
    }

    fn names(&self) -> Vec<String> {
        let entries = self.entries.iter().flatten();
        entries.map(|(name, _)| name.clone()).collect()
    }

    fn run(self) -> Result<Option<String>, EngineError> {
        let now;
        let seen = match &self.seen {
            Some(seen) => seen.wait(),
            None => {
                now = look_at_files(&self.dir(), &self.names(), self.removed);
                &now
            }
        };
        let entries = self.entries.as_deref();
        let files = entries.map(|entries| self.candidates(entries, seen));
        Self::delete_data_files(&self.base, &self.folder, files.as_ref(), seen)
    }

    /// Why a file of the job is not this torrent's to delete. An open torrent
    /// has written to the files it wants; for the rest only saved progress
    /// tells, and a file that is missing or replaced has none of it. One that
    /// was there first and is not verified never is. Older versions saved no
    /// progress: a torrent that had finished then had all that was ticked.
    fn why_kept(&self) -> impl Fn(usize, bool, &std::path::Path) -> Option<&'static str> + '_ {
        let (open, progress) = (self.open, &self.progress);
        let mut lost: HashSet<std::path::PathBuf> = HashSet::new();
        let mut elsewhere = false;
        if !open {
            if let Some(hold) = &self.hold {
                elsewhere = hold.bring_back;
                lost.extend(hold.missing.iter().map(Into::into));
            }
            if let Some(check) = &self.check {
                let found = crate::presence::look(check);
                lost.extend(found.missing.into_iter().map(Into::into));
            }
        }
        let old_finished = progress.is_empty() && self.completed;
        let root = std::path::PathBuf::from(content_dir(&self.base, &self.folder));
        let files = crate::reattach::torrent_files(&self.torrent).map_or(Vec::new(), |(_, f)| f);
        move |i, ticked, name| {
            let len = std::fs::metadata(root.join(name)).map(|m| m.len()).ok();
            let ours = progress.get(i).is_some_and(|p| *p > 0) && !lost.contains(name);
            let empty = len == Some(0) && (open || !progress.is_empty());
            let whole = files.get(i).is_some_and(|f| len == Some(f.len));
            if elsewhere || self.kept.iter().any(|(k, _)| *k == i) {
                Some("that may not be this torrent's")
            } else if ours || empty || (ticked && (open || (old_finished && whole))) {
                None
            } else if ticked && whole && !progress.is_empty() {
                Some("that look like unfinished files of this torrent")
            } else if !open && progress.is_empty() {
                Some("that may not be this torrent's (nothing was saved about what it downloaded)")
            } else {
                Some("that may not be this torrent's")
            }
        }
    }

    /// The files of `doubtful` that the piece hashes do not prove to be the
    /// torrent's, whole. Reads them, so only what fits no mark is asked for.
    fn strangers(&self, doubtful: HashSet<usize>, seen: &SeenFiles) -> HashSet<usize> {
        use crate::verification::{verify_torrent, FileOutcome, PieceOutcome};
        let report = match verify_torrent(&self.torrent, &self.dir(), Some(&doubtful)) {
            Ok(report) => report,
            Err(e) => {
                log::warn!("engine: cannot check files before deleting them: {e}");
                return doubtful;
            }
        };
        let piece_len = u64::from(report.piece_length);
        let mut proven = HashSet::new();
        for file in &report.files {
            let (start, end) = (file.offset, file.offset + file.len);
            // Pieces shared with an unticked file that is gone prove nothing.
            let mut pieces = report.pieces.iter().filter(|p| {
                let from = u64::from(p.index) * piece_len;
                from < end && from + piece_len > start
            });
            let longer = |stamp: &Stamp| stamp.len > file.len;
            if file.outcome == FileOutcome::Ok
                && pieces.any(|p| p.outcome == PieceOutcome::Verified)
                && !seen.get(&file.path).is_none_or(longer)
            {
                proven.insert(file.index);
            }
        }
        &doubtful - &proven
    }

    /// The job's files that no other job also claims, and why some were held
    /// back. A flat job shares its folder, so an unticked name there may be the
    /// user's own file.
    fn candidates(
        &self,
        entries: &[(String, bool)],
        seen: &SeenFiles,
    ) -> (Vec<String>, Option<&'static str>) {
        // Padding is never written: a file of that name is someone else's.
        let padding = crate::relocation::padding_indexes(&self.torrent);
        let mut claims: HashSet<std::path::PathBuf> = HashSet::new();
        let mut unknown: Vec<std::path::PathBuf> = Vec::new();
        let in_library = self.library.has_file();
        for (theirs, files) in &self.others {
            let Some(files) = files else {
                unknown.extend(std::fs::canonicalize(theirs).ok());
                continue;
            };
            for file in files {
                if let Ok(canon) = std::fs::canonicalize(theirs.join(file)) {
                    claims.insert(canon);
                }
            }
        }
        let root = std::path::PathBuf::from(content_dir(&self.base, &self.folder));
        let mut held_back = None;
        let why_kept = self.why_kept();
        let files: Vec<(usize, &String)> = entries
            .iter()
            .enumerate()
            .filter(|(i, (_, ticked))| !padding.contains(i) && (!self.flat || *ticked))
            .filter(|(i, (name, ticked))| {
                let Ok(canon) = std::fs::canonicalize(root.join(name)) else {
                    return true;
                };
                if in_library(&canon) {
                    held_back = Some("that are in a library folder");
                    return false;
                }
                if unknown.iter().any(|theirs| canon.starts_with(theirs)) {
                    held_back = Some("that a torrent without a file list could own");
                    return false;
                }
                if let Some(why) = why_kept(*i, *ticked, name.as_ref()) {
                    held_back.get_or_insert(why);
                    return false;
                }
                !claims.contains(&canon)
            })
            .map(|(i, (name, _))| (i, name))
            .collect();
        // An empty file holds nothing; one that was not seen or lies behind a
        // link is not deleted anyway.
        let in_doubt = |(i, name): &&(usize, &String)| {
            seen.get(*name).is_some_and(|stamp| {
                stamp.len > 0
                    && !self.unmarked
                    && !Self::linked(&root, name.as_ref())
                    && !self.marks.as_ref().is_some_and(|m| m.fits(*i, stamp))
            })
        };
        let doubtful: HashSet<usize> = files.iter().filter(in_doubt).map(|f| f.0).collect();
        let strangers = match doubtful.is_empty() {
            true => doubtful,
            false => self.strangers(doubtful, seen),
        };
        let files = files.into_iter().filter(|(i, name)| {
            let ours = !strangers.contains(i);
            if !ours {
                log::warn!("engine: kept {name}: not the file that was downloaded");
                held_back = Some("that are not the ones that were downloaded");
            }
            ours
        });
        let files = files.map(|(_, name)| name.clone()).collect();
        (files, held_back)
    }

    /// Whether any part of `rel` below `root` is a link or a junction.
    fn linked(root: &std::path::Path, rel: &std::path::Path) -> bool {
        let mut at = root.to_path_buf();
        rel.components().any(|part| {
            at.push(part);
            std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink())
        })
    }

    /// Delete a removed job's files and the folders that leaves empty, never
    /// anything else. Returns what to tell the user about what stayed.
    fn delete_data_files(
        base: &str,
        folder: &str,
        files: Option<&(Vec<String>, Option<&str>)>,
        seen: &SeenFiles,
    ) -> Result<Option<String>, EngineError> {
        let dir = std::path::PathBuf::from(content_dir(base, folder));
        let shown = dir.display();
        let own_folder = !folder.is_empty() && folder != ".";
        if !dir.exists() {
            return Ok(None);
        }
        // A content folder that is a link, or leads out, is not followed.
        if own_folder {
            let root = std::fs::canonicalize(base).map_err(StoreError::Io)?;
            let real = std::fs::canonicalize(&dir).map_err(StoreError::Io)?;
            if Self::linked(base.as_ref(), folder.as_ref())
                || real == root
                || !real.starts_with(&root)
                || !real.is_dir()
            {
                return Ok(Some(format!(
                    "{shown} is a link or is not inside {base}, so its files were left in place."
                )));
            }
        }
        let left = match files {
            Some((files, _)) => Self::safe_remove_files(&dir, files, seen),
            None => Ok(Left::default()),
        };
        // `remove_dir` only ever takes an empty folder.
        let stayed = own_folder && std::fs::remove_dir(&dir).is_err() && dir.exists();
        let left = left?;
        Ok(match files {
            _ if left.replaced => Some(format!("{REPLACED} were kept in {shown}.")),
            None if stayed || !own_folder => Some(format!(
                "The list of files could not be read, so they were left in {shown}."
            )),
            Some((_, Some(which))) => Some(format!("Files {which} were kept in {shown}.")),
            Some(_) if stayed => Some(format!("Other files were kept in {shown}.")),
            Some(_) if left.links => Some(format!("Linked files were kept in {shown}.")),
            _ => None,
        })
    }

    /// Delete the listed files under `dir`, then the folders on their way that
    /// are empty. Nothing is deleted through a link, and only what was `seen`.
    fn safe_remove_files(
        dir: &std::path::Path,
        files: &[String],
        seen: &SeenFiles,
    ) -> Result<Left, EngineError> {
        use std::path::{Component, Path, PathBuf};
        let base_canon = match std::fs::canonicalize(dir) {
            Ok(p) => p,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Left::default()),
            Err(e) => return Err(StoreError::Io(e).into()),
        };
        let mut left = Left::default();
        let mut parents: Vec<PathBuf> = Vec::new();
        let mut unsafe_path: Option<EngineError> = None;
        let mut failed: Vec<io::Error> = Vec::new();
        for name in files {
            let rel = Path::new(name);
            let has_only_normal = rel
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
            if rel.is_absolute() || !has_only_normal {
                unsafe_path.get_or_insert_with(|| {
                    EngineError::Backend(format!("refusing to delete unsafe path: {name}"))
                });
                continue;
            }
            // `remove_dir` would take a junction itself.
            parents.extend(
                rel.ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty() && !Self::linked(dir, p))
                    .map(|p| dir.join(p)),
            );
            let path = dir.join(rel);
            let canon = match std::fs::canonicalize(&path) {
                Ok(p) => p,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    failed.push(e);
                    continue;
                }
            };
            if canon == base_canon || !canon.starts_with(&base_canon) {
                unsafe_path.get_or_insert_with(|| {
                    EngineError::Backend(format!("refusing to delete outside the folder: {name}"))
                });
                continue;
            }
            if Self::linked(dir, rel) {
                left.links = true;
                continue;
            }
            if !canon.is_file() {
                continue;
            }
            if !seen.get(name).is_some_and(|was| was.still_at(&path)) {
                log::warn!("engine: kept {}: not the file it was", path.display());
                left.replaced = true;
                continue;
            }
            if let Err(e) = std::fs::remove_file(&path) {
                failed.push(e);
            }
        }
        parents.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        parents.dedup();
        for parent in parents {
            let inside = std::fs::canonicalize(&parent)
                .is_ok_and(|c| c != base_canon && c.starts_with(&base_canon));
            if inside {
                // Fails, as it should, when something is left in it.
                let _ = std::fs::remove_dir(&parent);
            }
        }
        if let Some(e) = unsafe_path {
            return Err(e);
        }
        match failed.first() {
            Some(e) => Err(EngineError::Refused(format!(
                "could not delete {} file(s) in {}: {e}{}",
                failed.len(),
                dir.display(),
                if left.replaced {
                    format!(". {REPLACED} were kept there too.")
                } else {
                    String::new()
                }
            ))),
            None => Ok(left),
        }
    }
}

impl<B: Backend> Engine<B> {
    fn in_episode_history(&self, id: &str) -> bool {
        use crate::store::EpisodeHistoryEntry;
        let recorded = match self.store.episode_history_entry() {
            EpisodeHistoryEntry::Loaded(history) => history.records.iter().any(|r| r.job_id == id),
            EpisodeHistoryEntry::Missing => false,
            // Cannot tell: keeping a copy too many is the harmless side.
            EpisodeHistoryEntry::Unreadable(_) => true,
        };
        recorded
            || self.store.load_series().is_ok_and(|list| {
                list.iter()
                    .any(|s| s.episodes.values().any(|e| e.job_id == id))
            })
    }

    /// Something was downloaded or found, so there are files to locate later.
    fn has_data(&self, id: &str) -> bool {
        let job = &self.jobs[id];
        job.completed_at.is_some() || self.progress_of(job).iter().any(|p| *p > 0)
    }

    fn keep_for_locate(&self, id: &str, by_hand: bool) -> Result<(), EngineError> {
        let job = &self.jobs[id];
        let Some(mut resume) = self.resume_file(id, job)? else {
            // Nothing says where it came from. Only an episode's row offers it.
            return if by_hand {
                Ok(())
            } else {
                Err(EngineError::NotReady(id.to_owned()))
            };
        };
        resume.output_dir = Some(self.effective_output_dir(&job.output_dir));
        resume.paused = job.state == JobState::Paused;
        resume.forced = self.forced.contains(id);
        resume.hold = None;
        resume.unhandled = None;
        let mut tags = self.store.load_tags()?.tags_for(id);
        // An older copy is only still here when its tags were never put back.
        if let Some(older) = self.removed(id) {
            tags.extend(older.tags);
            tags.sort();
            tags.dedup();
        }
        // The group is cleared once the removal is noticed, so it is read now.
        let group = self
            .store
            .load_automation()
            .ok()
            .and_then(|auto| auto.group_of.get(id).cloned())
            .or_else(|| self.removed(id).and_then(|older| older.group));
        let bytes = serde_json::to_vec(&Kept {
            resume,
            tags,
            group,
        })?;
        self.store.save_kept(id, &bytes, by_hand)?;
        Ok(())
    }

    /// The kept copy of a removed download; `None` when missing or unreadable.
    pub fn removed(&self, id: &str) -> Option<Removed> {
        let kept: Kept = serde_json::from_slice(&self.store.load_kept(id)?).ok()?;
        Some(Removed {
            resume: kept.resume,
            tags: kept.tags,
            group: kept.group,
        })
    }

    /// A download known only by its torrent, as a fresh add would place it.
    pub fn removed_default(&self, id: &str, torrent: Vec<u8>) -> Result<Removed, EngineError> {
        let settings = self.store.load_settings()?;
        let files =
            crate::peersession::list_files_from_bytes(&torrent).map_err(EngineError::Backend)?;
        let meta = librqbit::torrent_from_bytes(&torrent)
            .map_err(|e| EngineError::Backend(e.to_string()))?;
        let name = meta
            .info
            .data
            .validate()
            .ok()
            .and_then(|info| info.name().map(|n| n.into_owned()))
            .unwrap_or_else(|| id.to_owned());
        let layout = settings.ui.layout();
        let folder = match layout {
            crate::store::ContentLayout::Original if files.len() < 2 => String::new(),
            crate::store::ContentLayout::Original => data_folder_name(&name, id),
            _ => folder_for_layout(layout, &name, id),
        };
        let resume = serde_json::json!({
            "name": name,
            "backend": crate::peersession::Source::TorrentBytes { bytes: torrent },
            "output_dir": settings.save_path,
            "folder": folder,
            "layout": layout,
            "added_at": now_unix(),
        });
        Ok(Removed {
            resume: serde_json::from_value(resume)?,
            tags: Vec::new(),
            group: None,
        })
    }

    /// Where the removed download was, for the check of the folder chosen now.
    pub fn removed_placement(&self, removed: &Removed, torrent: Vec<u8>) -> Placement {
        let resume = &removed.resume;
        Placement {
            torrent,
            output_dir: self.effective_output_dir(resume.output_dir.as_deref().unwrap_or_default()),
            folder: resume.folder.clone().unwrap_or_default(),
            layout: resume.layout_resolved(),
            selected: resume.only_files.clone(),
            progress: with_protected(resume.progress.clone(), &resume.protected),
        }
    }

    /// Write the removed download back as a held job, in one write, and load it
    /// like any saved job. `progress` is what was just found good.
    pub fn restore_held(
        &mut self,
        id: &str,
        removed: Removed,
        torrent: Vec<u8>,
        progress: Vec<u64>,
    ) -> Result<(), EngineError> {
        if self.jobs.contains_key(id) {
            return Err(EngineError::Refused(
                "it is in the list now; try again".to_owned(),
            ));
        }
        let mut resume = removed.resume;
        resume.hold = Some(SavedHold {
            paused: resume.paused,
            forced: resume.forced,
            bring_back: true,
        });
        resume.paused = true;
        resume.forced = false;
        resume.progress = progress;
        resume.metadata = Some(torrent);
        self.store
            .save_resume(id, &serde_json::to_vec_pretty(&resume)?)?;
        self.restore_resumes(Some(id))?;
        Ok(())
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

    pub fn torrent_count(&self) -> usize {
        self.order.len()
    }

    pub fn save_all(&mut self) -> Result<(), EngineError> {
        self.note_activity();
        let ids: Vec<String> = self.order.clone();
        let mut first_err: Option<EngineError> = None;
        for id in ids {
            // At exit no further tick comes.
            self.count_fetched(&id);
            let Some(job) = self.jobs.get(&id) else {
                continue;
            };
            if let Some(handle) = &job.handle {
                self.backend.save_pieces(handle);
            }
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
        self.vpn_paused = self.store.load_vpn_paused();
        self.restore_resumes(None)
    }

    fn restore_resumes(&mut self, only: Option<&str>) -> Result<Vec<String>, EngineError> {
        let mut pending = Vec::new();
        let mut broken: Vec<(String, String)> = Vec::new();
        let mut warnings = Vec::new();
        for id in self.store.list_resumes()? {
            if self.jobs.contains_key(&id) || only.is_some_and(|only| only != id) {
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
        self.order.extend(pending.iter().map(|(id, _)| id.clone()));
        // Slots go by priority; the list itself keeps the order set by hand.
        pending.sort_by_key(|(_, file)| Reverse(file.priority));
        for (id, file) in pending {
            self.backend.set_extra_trackers(&id, &file.extra_trackers);
            let layout = file.layout_resolved();
            let folder = file.folder_resolved(&id);
            if let Some(only) = &file.only_files {
                self.pending_only
                    .insert(id.clone(), only.iter().copied().collect());
            }
            if let Some(order) = &file.file_priorities {
                self.pending_priorities.insert(id.clone(), order.clone());
            }
            if file.skip_files {
                self.unchosen.insert(id.clone());
            }
            if let Some(l) = file.limits.filter(|l| !l.is_default()) {
                self.limits.insert(id.clone(), l);
            }
            if let Some(sequential) = file.sequential {
                self.sequential.insert(id.clone(), sequential);
            }
            let paused = file.hold.map_or(file.paused, |h| h.paused);
            let forced = file.hold.map_or(file.forced, |h| h.forced);
            // Paused by the VPN, not by the user: still forced when it resumes.
            if forced && (!paused || self.vpn_paused.contains(&id)) {
                self.forced.insert(id.clone());
            }
            let state = if paused {
                JobState::Paused
            } else {
                JobState::Queued
            };
            if let Some(source) = &file.backend {
                let source = serde_json::to_vec(source)?;
                self.backend
                    .remember_restored(&id, &source, file.metadata.as_deref());
            }
            let mut disk = self.new_disk_state();
            disk.progress = file.progress.clone();
            disk.saved = file.progress.clone();
            disk.metadata = file.metadata.clone();
            disk.protected = file.protected.clone();
            disk.kept_seen = file.kept_seen.clone();
            disk.hold = file.hold.map(|saved| Hold {
                bring_back: saved.bring_back,
                ..Hold::default()
            });
            let restored = id.clone();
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
                    checking: false,
                    idle_secs: 0,
                    priority: file.priority,
                    extra_trackers: file.extra_trackers.clone(),
                    activity: file.activity.clone(),
                    uploaded_total: file.uploaded_total,
                    last_uploaded: 0,
                    fetched_total: 0,
                    last_fetched: 0,
                    active_secs: file.active_secs,
                    seeded_secs: file.seeded_secs,
                    downloaded_session: 0,
                    downloaded_total: file.downloaded_total,
                    completed_at: file.completed_at,
                    // An older version saved a finished torrent it had paused
                    // this way; the file check confirms the files.
                    finished_on_load: file
                        .finished
                        .unwrap_or(file.paused && file.completed_at.is_some()),
                    unhandled: file.unhandled,
                    added_at: file.added_at,
                    disk,
                },
            );
            self.restore_stats(&restored);
            self.restore_marks(&restored, file.marks.clone());
            self.submit_check(&restored);
            if self.may_start(&id)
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
            let disk = self.new_disk_state();
            self.jobs.insert(
                id,
                JobEntry {
                    disk,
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
                    checking: false,
                    idle_secs: 0,
                    priority: Priority::Normal,
                    extra_trackers: Vec::new(),
                    activity: Vec::new(),
                    uploaded_total: 0,
                    last_uploaded: 0,
                    fetched_total: 0,
                    last_fetched: 0,
                    active_secs: 0,
                    seeded_secs: 0,
                    downloaded_session: 0,
                    downloaded_total: 0,
                    completed_at: None,
                    finished_on_load: false,
                    unhandled: None,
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
        let elapsed = whole_secs_since(&mut self.last_tick, Instant::now());
        self.tick_elapsed(elapsed);
    }

    /// Same as [`Engine::tick`] with an injected gap (deterministic tests).
    /// Gaps clamp at `MAX_TICK_GAP_SECS`.
    pub fn tick_elapsed(&mut self, elapsed: u64) {
        let elapsed = elapsed.min(MAX_TICK_GAP_SECS);
        self.ticks += 1;
        self.deleting.retain(|d| d.held.strong_count() > 0);
        // A stop that failed when the VPN dropped is tried again.
        if !self.network_open() {
            for id in self.vpn_paused.clone() {
                if let Err(e) = self.stop_for_vpn(&id) {
                    log::warn!("engine: still cannot pause {id} for the VPN: {e}");
                }
            }
        }
        self.keep_metered_hold();
        // Jobs that were being moved or held when the VPN came back.
        if self.ticks.is_multiple_of(30) && !self.vpn_paused.is_empty() {
            self.resume_after_vpn();
        }
        // Held jobs: the files may have been put back. Others: progress must
        // not wait for a clean exit to be saved.
        if self.ticks.is_multiple_of(30) {
            for id in self.order.clone() {
                if self.is_held(&id) {
                    self.submit_check(&id);
                }
                self.save_new_progress(&id);
            }
        }
        if self.ticks.is_multiple_of(SAVE_PIECES_TICKS) {
            let active = |job: &&JobEntry<B::Handle>| job.state == JobState::Active;
            for handle in self
                .jobs
                .values()
                .filter(active)
                .filter_map(|j| j.handle.as_ref())
            {
                self.backend.save_pieces(handle);
            }
        }
        for id in self.order.clone() {
            if self.jobs.get(&id).is_some_and(|j| j.disk.resend) {
                self.submit_check(&id);
            }
        }
        self.apply_checks();
        let ratio = self.share_ratio;
        let time_limit = self.seed_time_secs;
        let now = now_unix();
        let mut pause_ids = Vec::new();
        let mut remove_ids = Vec::new();
        let mut finished: Vec<(String, u64, bool)> = Vec::new();
        for id in self.order.clone() {
            let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
            if let Some(handle) = handle {
                self.start_when_checked(&id, &handle);
                let Snapshot {
                    stats,
                    checking,
                    progress,
                } = self.backend.snapshot(&handle);
                let session_up = self.backend.session_uploaded(&handle);
                // A completion that waits for another move still has to run.
                let busy = self.is_moving(&id)
                    || self.completions.iter().any(|c| c.id == id)
                    || self.left_unhandled(&id);
                let mut stop = false;
                if !checking {
                    let mut left = self.jobs[&id].disk.protected.clone();
                    left.retain(|(i, len)| progress.get(*i).is_none_or(|p| p < len));
                    self.set_protected(&id, left);
                    self.stop_blocked(&id, &handle, elapsed, &stats);
                }
                if let Some(job) = self.jobs.get_mut(&id) {
                    let mut first_look = false;
                    if !checking && !progress.is_empty() {
                        first_look = job.disk.progress.is_empty();
                        job.disk.progress = progress;
                    }
                    job.uploaded_total += session_up.saturating_sub(job.last_uploaded);
                    job.last_uploaded = session_up;
                    let fetched_before = job.fetched_total;
                    job.add_fetched(stats.fetched_bytes);
                    job.active_secs += elapsed;
                    // While checking, the bytes are those looked at, not those here.
                    let complete = !checking
                        && stats.size_bytes > 0
                        && stats.downloaded_bytes >= stats.size_bytes;
                    let got_data = job.fetched_total > fetched_before
                        || stats.downloaded_bytes > job.stats.downloaded_bytes;
                    if checking || complete || got_data || job.state != JobState::Active {
                        job.idle_secs = 0;
                    } else {
                        job.idle_secs += elapsed;
                    }
                    // It was all here before (an import): nothing finished now.
                    let found = complete && first_look && job.fetched_total == 0;
                    if complete && (found || job.state == JobState::Active) {
                        if job.state == JobState::Active {
                            job.state = JobState::Done;
                        }
                        // First completion wins: pause/resume must not restart the clock.
                        if job.completed_at.is_none() {
                            job.completed_at = Some(now);
                            finished.push((id.clone(), stats.size_bytes, found));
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
                    let time_limit = match self.limits.get(&id) {
                        Some(l) if l.seed_minutes > 0 => u64::from(l.seed_minutes) * 60,
                        _ => time_limit,
                    };
                    let time_met = time_limit > 0
                        && job.state == JobState::Done
                        && job.seeded_secs >= time_limit;
                    stop = (ratio_met || time_met) && !busy;
                    job.stats = stats;
                    job.checking = checking;
                }
                if stop {
                    if self.seed_remove {
                        remove_ids.push(id);
                    } else {
                        if let Err(e) = self.stop_torrent(&id, &handle, B::pause_torrent) {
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
        for (id, size_bytes, found) in finished {
            self.push_completion(&id, size_bytes, found);
        }
        for id in self.order.clone() {
            let job = &self.jobs[&id];
            let ready = job.is_complete() && job.disk.hold.is_none() && !job.disk.unchecked;
            if ready && self.left_unhandled(&id) {
                self.push_completion(&id, job.stats.size_bytes, job.unhandled == Some(true));
            }
        }
        // Remove without deleting data; failures surface as job errors.
        for id in remove_ids {
            let name = self
                .jobs
                .get(&id)
                .map(|j| j.name.clone())
                .unwrap_or_default();
            // A restored job reaches its goal without a fresh completion
            // event; capture its location and files now, while the backend
            // still knows them, so history can be completed after removal.
            // The snapshot is history-only: move/script already ran when
            // the job first finished.
            let unsent_completion = if self.completions_sent.contains(&id) {
                None
            } else {
                Some(CompletedJob {
                    dir: self.content_dir(&id).to_string_lossy().into_owned(),
                    generation: self.generation(&id).unwrap_or_default(),
                    completed_at: self.jobs.get(&id).and_then(|j| j.completed_at),
                    size_bytes: self.jobs.get(&id).map(|j| j.stats.size_bytes).unwrap_or(0),
                    video_files: self
                        .file_list(&id)
                        .ok()
                        .flatten()
                        .map(|list| list.into_iter().map(|f| f.path).collect())
                        .unwrap_or_default(),
                    id: id.clone(),
                    name: name.clone(),
                    history_only: true,
                })
            };
            match self.remove(&id, false) {
                Ok(_) => {
                    if let Some(done) = unsent_completion {
                        self.completions.push(done);
                    }
                }
                Err(e) => {
                    // remove() can drop the job and still fail (resume
                    // cleanup): the snapshot is kept whenever the job
                    // really left the queue.
                    if !self.jobs.contains_key(&id) {
                        if let Some(done) = unsent_completion {
                            self.completions.push(done);
                        }
                    }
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
        if self.smart_queue {
            self.return_borrowed();
        }
        self.admit();
        self.note_activity();
    }

    /// Finished in an earlier run that ended before the rest was done.
    fn left_unhandled(&self, id: &str) -> bool {
        !self.completions_sent.contains(id)
            && self.jobs.get(id).is_some_and(|j| j.unhandled.is_some())
    }

    /// The completion is dealt with, so a restart does not repeat it. After an
    /// error it is not, and the next start does it again.
    pub fn completion_handled(&mut self, done: &CompletedJob) -> Result<(), EngineError> {
        if self.generation(&done.id) != Some(done.generation) {
            return Ok(());
        }
        let Some(job) = self.jobs.get_mut(&done.id) else {
            return Ok(());
        };
        let before = job.unhandled.take();
        let saved = self.save_job_resume(&done.id, &self.jobs[&done.id]);
        let saved = saved.and_then(|()| Ok(self.store.sync_dirs().map_err(StoreError::Io)?));
        if saved.is_err() {
            if let Some(job) = self.jobs.get_mut(&done.id) {
                job.unhandled = before;
            }
        }
        saved
    }

    fn push_completion(&mut self, id: &str, size_bytes: u64, history_only: bool) {
        // A paused torrent is not open after a restart, but its files are known.
        let video_files = self
            .listed_files_for(id, &self.jobs[id])
            .map(|list| list.into_iter().map(|f| f.path).collect())
            .unwrap_or_default();
        if let Some(job) = self.jobs.get_mut(id) {
            job.unhandled = Some(history_only);
        }
        // Now, not with the next save: a crash must not lose it.
        if let Err(e) = self.save_job_resume(id, &self.jobs[id]) {
            log::error!("engine: cannot save that {id} finished: {e}");
        }
        self.completions_sent.insert(id.to_owned());
        self.completions.push(CompletedJob {
            id: id.to_owned(),
            name: self.jobs[id].name.clone(),
            size_bytes,
            dir: self.content_dir(id).to_string_lossy().into_owned(),
            generation: self.jobs[id].disk.generation,
            completed_at: self.jobs[id].completed_at,
            video_files,
            history_only,
        });
    }

    /// Downloads that finished since the last call, oldest first.
    pub fn take_completions(&mut self) -> Vec<CompletedJob> {
        std::mem::take(&mut self.completions)
    }

    /// Jobs the user or a seeding goal removed since the last call, without
    /// those added again meanwhile.
    pub fn take_removed(&mut self) -> Vec<String> {
        let mut ids = std::mem::take(&mut self.removed_ids);
        ids.retain(|id| !self.jobs.contains_key(id));
        ids
    }

    /// Hand back one that cannot be handled yet.
    pub fn retry_completion(&mut self, job: CompletedJob) {
        self.completions.push(job);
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

    pub fn is_moving(&self, id: &str) -> bool {
        self.moves.get(id).is_some_and(|m| m.strong_count() > 0)
    }

    fn ensure_not_moving(&self, id: &str) -> Result<(), EngineError> {
        if self.is_moving(id) {
            return Err(EngineError::Refused(
                "its files are being moved; try again when that is finished".to_owned(),
            ));
        }
        Ok(())
    }

    /// First half of moving a job's files to `new_dir`: take it out of the
    /// backend (keeping its data) and describe the move. The caller moves
    /// the files without holding the engine lock and then calls
    /// [`Engine::relocate_finish`], whatever the outcome. It calls
    /// `reattach::settle_deletes` before.
    pub fn relocate_begin(&mut self, id: &str, new_dir: &str) -> Result<RelocatePlan, EngineError> {
        self.ensure_not_held(id)?;
        let (handle, folder, was_paused) = {
            let job = self
                .jobs
                .get(id)
                .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
            self.ensure_not_moving(id)?;
            (
                job.handle.clone(),
                job.folder.clone(),
                job.state == JobState::Paused,
            )
        };
        // Not started since a restart: no handle, and the saved torrent lists the files.
        let files: Vec<String> = match &handle {
            Some(handle) => self
                .backend
                .file_list(handle)
                .unwrap_or_default()
                .into_iter()
                .map(|f| f.path)
                .collect(),
            None => self.flat_entries(id)?.into_iter().map(|f| f.0).collect(),
        };
        let have = handle.as_ref().and_then(|h| self.backend.have_pieces(h));
        let had = match have {
            Some(pieces) => Some(pieces.have),
            None if self.jobs[id].completed_at.is_some() => None,
            None => Some(Vec::new()),
        };
        let old_base = self.content_dir(id);
        let mut new_base = std::path::PathBuf::from(new_dir);
        if !folder.is_empty() && folder != "." {
            new_base.push(&folder);
        }
        if old_base == new_base {
            return Err(EngineError::Backend("already in that folder".to_owned()));
        }
        self.refuse_library(new_dir)?;
        self.refuse_library(&new_base)?;
        if self.delete_in_the_way(id, new_base.clone()) != Some(false) {
            return Err(EngineError::Refused(
                "files of a removed torrent are still being deleted there; try again when that is finished"
                    .to_owned(),
            ));
        }
        // All of them: the move first finishes a journal left behind, and that
        // reads the resumes to see which old files are in use.
        self.save_all()?;
        if let Some(handle) = &handle {
            // The selection goes with the handle: keep it for the next open.
            if let Some(only) = self.selection(id) {
                self.pending_only
                    .insert(id.to_owned(), only.into_iter().collect());
            }
            if let Some(order) = self.backend.current_priorities(handle) {
                self.pending_priorities
                    .entry(id.to_owned())
                    .or_insert(order);
            }
            self.stop_torrent(id, handle, B::remove_torrent)?;
        }
        self.applied_limits.remove(id);
        self.moving.insert(id.to_owned());
        let held = std::sync::Arc::new(());
        self.moves
            .insert(id.to_owned(), std::sync::Arc::downgrade(&held));
        let mut kept = Vec::new();
        if let Some(job) = self.jobs.get_mut(id) {
            job.handle = None;
            job.state = JobState::Paused;
            kept.extend(job.disk.protected.iter().map(|(i, _)| *i));
        }
        Ok(RelocatePlan {
            id: id.to_owned(),
            old_base,
            new_base,
            files,
            new_output_dir: new_dir.to_owned(),
            was_paused,
            kept,
            had,
            _held: held,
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
        let mut failure = moved.err();
        let Some(job) = self.jobs.get_mut(&plan.id) else {
            return failure.or_else(|| Some("the torrent is no longer in the list".to_owned()));
        };
        // Existing files are reused and verified, not rewritten.
        job.overwrite = true;
        job.handle = None;
        job.state = if plan.was_paused {
            JobState::Paused
        } else {
            JobState::Queued
        };
        let before = (job.output_dir.clone(), job.disk.protected.clone());
        if failure.is_none() {
            job.output_dir = plan.new_output_dir.clone();
            self.forget_left_behind(&plan.id);
            failure = self.save_moved(plan).err().map(|e| {
                format!("the new location cannot be saved ({e}); the files stay where they were")
            });
        }
        if failure.is_some() {
            let job = self.jobs.get_mut(&plan.id).expect("checked above");
            (job.output_dir, job.disk.protected) = before;
            if let Err(e) = self.save_job_resume(&plan.id, &self.jobs[&plan.id]) {
                log::error!("engine: cannot save job {} after relocate: {e}", plan.id);
            }
        }
        if !plan.was_paused {
            self.admit();
        }
        failure
    }

    /// The originals go next, so the new place has to be on disk: a save can
    /// also be skipped without an error.
    fn save_moved(&self, plan: &RelocatePlan) -> Result<(), EngineError> {
        self.save_job_resume(&plan.id, &self.jobs[&plan.id])?;
        let saved = self.resume_for(&plan.id)?.and_then(|r| r.output_dir);
        if saved.as_ref() != Some(&plan.new_output_dir) {
            return Err(EngineError::NotReady(plan.id.clone()));
        }
        Ok(())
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
        // Also for a paused torrent that was not opened since the start.
        let files = self.flat_entries(id).unwrap_or_default();
        let files = files.into_iter().map(|(path, _)| path).collect();
        Ok(JobLocation {
            never_opened: job.handle.is_none()
                && job.completed_at.is_none()
                && job.disk.progress.is_empty(),
            id: id.to_owned(),
            generation: job.disk.generation,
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
        self.ensure_not_held(id)?;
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
            generation: loc.generation,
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
        self.ensure_same(&ctx.id, ctx.generation)?;
        if self.moving.contains(&ctx.id) {
            return Err(EngineError::Backend(format!(
                "{} is being moved; try again when the move finishes",
                ctx.id
            )));
        }
        // A piece shared with an unticked kept file that is away is not in the
        // report, but it is what the torrent stopped for.
        let stopped =
            |j: &JobEntry<B::Handle>| j.state == JobState::Error && !j.disk.protected.is_empty();
        if report.complete && !self.jobs.get(&ctx.id).is_some_and(stopped) {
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
            self.stop_torrent(&id, handle, B::remove_torrent)?;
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
            job.stats = TorrentStats::default();
            job.finished_on_load = false;
            job.overwrite = true;
            job.error = None;
            job.state = JobState::Queued;
        }
        // Resume file carries the source; it was saved just above.
        if immediate {
            if let Err(e) = self.admit_one(&id, None) {
                if let Some(job) = self.jobs.get_mut(&id).filter(|_| was_paused) {
                    job.state = JobState::Paused;
                    // The open may have saved it as one that runs.
                    if let Err(e) = self.save_job_resume(&id, &self.jobs[&id]) {
                        log::error!("engine: cannot save that {id} is paused: {e}");
                    }
                }
                return Err(e);
            }
        }
        if was_paused {
            if let Some(job) = self.jobs.get(&id) {
                self.save_job_resume(&id, job)?;
            }
            let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
            if let Some(handle) = handle {
                self.stop_torrent(&id, &handle, B::pause_torrent)?;
            }
            if let Some(job) = self.jobs.get_mut(&id) {
                job.state = JobState::Paused;
            }
        }
        if let Some(job) = self.jobs.get(&id) {
            self.save_job_resume(&id, job)?;
        }
        self.admit();
        self.ensure_not_held(&id)?;
        Ok(true)
    }

    fn selection(&self, id: &str) -> Option<Vec<usize>> {
        let mut selected: Vec<usize> = match self.pending_only.get(id) {
            Some(set) => set.iter().copied().collect(),
            None => self
                .backend
                .current_only(self.jobs.get(id)?.handle.as_ref()?)?,
        };
        selected.sort_unstable();
        Some(selected)
    }

    /// The folders of every job except `skip`, and those a delete still runs in.
    pub fn other_folders(&self, skip: &str) -> Vec<OtherFolder> {
        self.order
            .iter()
            .filter(|id| id.as_str() != skip)
            .filter_map(|id| Some((id, self.jobs.get(id)?)))
            .map(|(id, job)| {
                let files: Option<Vec<String>> = self
                    .listed_files_for(id, job)
                    .map(|list| list.into_iter().map(|f| f.path).collect());
                OtherFolder {
                    id: id.clone(),
                    name: job.name.clone(),
                    dir: self.content_dir(id),
                    flat: is_flat_layout(
                        job.layout,
                        &job.folder,
                        files.as_ref().map(|list| list.len()),
                    ),
                    files,
                }
            })
            .chain(self.deleting().cloned())
            .collect()
    }

    /// The folders of every job, and those they are saved in.
    pub(crate) fn torrent_dirs(&self) -> Vec<std::path::PathBuf> {
        let content = self.other_folders("").into_iter().map(|o| o.dir);
        let saved = self.jobs.values().map(|j| &j.output_dir);
        let saved = saved.map(|dir| self.effective_output_dir(dir).into());
        content.chain(saved).collect()
    }

    /// No torrent uses a folder that overlaps a library folder.
    pub(crate) fn refuse_library(
        &self,
        dir: impl AsRef<std::path::Path>,
    ) -> Result<(), EngineError> {
        self.refuse_library_files(dir.as_ref().into(), Vec::new())
    }

    fn refuse_library_files(
        &self,
        dir: std::path::PathBuf,
        files: Vec<std::path::PathBuf>,
    ) -> Result<(), EngineError> {
        library_folders::refuse(&self.store, &[dir], &files).map_err(EngineError::Refused)
    }

    /// The library folders, for a delete of the files in `dir`. Goes by the
    /// names only: the delete itself looks where the files really are.
    fn library_apart_from(&self, dir: &std::path::Path) -> Result<LibraryFolders, EngineError> {
        let folders = LibraryFolders::load(&self.store)
            .map_err(|e| EngineError::Refused(format!("nothing was deleted: {e}")))?;
        match folders.named_like(dir) {
            Some(library) => Err(EngineError::Refused(format!(
                "nothing was deleted: the library folder {} is not apart from {}; remove the torrent without deleting its data, or choose another library folder",
                library.path,
                dir.display()
            ))),
            None => Ok(folders),
        }
    }

    /// Claim the one Locate / Download again slot for `id`.
    pub fn begin_action(&self, id: &str) -> Result<BusyGuard, EngineError> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if busy.is_some() {
            return Err(EngineError::Refused(
                "another Locate or Download again is still running".to_owned(),
            ));
        }
        *busy = Some(id.to_owned());
        Ok(BusyGuard(self.busy.clone()))
    }

    pub fn reattach_begin(&mut self, id: &str) -> Result<ReattachContext, EngineError> {
        let busy = self.begin_action(id)?;
        self.reattach_context(id, busy)
    }

    /// `reattach_begin` for a caller that already holds the one action slot.
    pub fn reattach_context(
        &self,
        id: &str,
        busy: BusyGuard,
    ) -> Result<ReattachContext, EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        if job.disk.hold.is_none() || job.handle.is_some() {
            return Err(EngineError::Refused(
                "this torrent is not missing any files".to_owned(),
            ));
        }
        let torrent = self
            .location_context(id)?
            .bytes
            .or_else(|| job.disk.metadata.clone())
            .ok_or_else(|| EngineError::NotReady(id.to_owned()))?;
        let placement = Placement {
            torrent,
            output_dir: self.effective_output_dir(&job.output_dir),
            folder: job.folder.clone(),
            layout: job.layout,
            selected: self.selection(id),
            progress: with_protected(job.disk.progress.clone(), &job.disk.protected),
        };
        Ok(ReattachContext {
            id: id.to_owned(),
            generation: job.disk.generation,
            placement,
            others: self.other_folders(id),
            busy,
        })
    }

    /// Open the held torrent at its checked folder. Until that open succeeds
    /// nothing changes: the hold and the old location stay.
    pub fn reattach_commit(
        &mut self,
        ctx: &ReattachContext,
        checked: Checked,
    ) -> Result<(), EngineError> {
        let id = ctx.id.as_str();
        let old = &ctx.placement;
        let unchanged = self.jobs.get(id).is_some_and(|j| {
            j.disk.generation == ctx.generation
                && j.disk.hold.is_some()
                && j.handle.is_none()
                && j.folder == old.folder
                && self.effective_output_dir(&j.output_dir) == old.output_dir
        }) && self.selection(id) == old.selected;
        if !unchanged {
            return Err(EngineError::Refused(
                "the torrent changed while its files were checked; try again".to_owned(),
            ));
        }
        if self.other_folders(id) != checked.others {
            return Err(EngineError::Refused(
                "another torrent changed while the files were checked; try again".to_owned(),
            ));
        }
        let flat = is_flat_layout(checked.layout, &checked.folder, Some(checked.files.len()));
        if let Some(name) = folder_clash(&checked.root, flat, &checked.files, &checked.claims) {
            return Err(EngineError::Refused(format!(
                "that folder is also used by \"{name}\""
            )));
        }
        self.refuse_library(&checked.root)?;
        let priorities = self.pending_priorities.get(id).cloned();
        self.backend.configure_add(
            id,
            &AddSpec {
                output_dir: checked.output_dir.clone(),
                folder: checked.folder.clone(),
                only_files: old.selected.clone(),
                file_priorities: priorities.clone(),
                sequential: self.sequential.get(id).copied(),
            },
        );
        let created = checked.plan.contains(&Expect::Absent);
        let kept = checked.plan.iter().enumerate();
        let protected = kept.filter_map(|(i, expect)| match expect {
            // An empty file has nothing to protect.
            Expect::Protected { len, .. } if *len > 0 => Some((i, *len)),
            _ => None,
        });
        let protected = protected.collect();
        // Complete files are all protected here.
        let seen = KeptSeen::new(&checked.root, &checked.plan, |_| false);
        // Paused in the backend: nothing runs before the save below.
        let handle = self
            .backend
            .add_guarded(id, &checked.root, checked.root_id, checked.plan)?;
        if let Some(only) = &old.selected {
            self.backend
                .set_only_files(&handle, &only.iter().copied().collect());
        }
        if let Some(order) = &priorities {
            self.backend.set_file_priorities(&handle, order);
        }
        let slot_free = self.forced.contains(id)
            || (self.disk_block.is_none() && self.active_count() < self.caps.max_active as usize);
        let job = self.jobs.get_mut(id).expect("checked above");
        let before = (
            std::mem::replace(&mut job.output_dir, checked.output_dir),
            std::mem::replace(&mut job.folder, checked.folder),
            std::mem::replace(&mut job.layout, checked.layout),
            job.disk.clone(),
            job.state,
            // What was shown for the old files says nothing about these.
            std::mem::take(&mut job.stats),
            std::mem::replace(&mut job.finished_on_load, false),
            job.completed_at,
        );
        let found = checked.complete && job.completed_at.is_none();
        if found {
            job.completed_at = Some(now_unix());
        }
        job.disk.hold = None;
        job.disk.protected = protected;
        job.disk.kept_seen = Some(seen);
        job.disk.progress = checked.progress;
        job.disk.start_when_checked = true;
        job.handle = Some(handle.clone());
        job.checking = true;
        job.error = None;
        if job.state != JobState::Paused {
            job.state = if slot_free {
                JobState::Active
            } else {
                JobState::Queued
            };
        }
        let job = &self.jobs[id];
        if let Err(e) = self.save_job_resume(id, job) {
            let left = if created {
                format!(
                    "; empty files created in {} were left there",
                    checked.root.display()
                )
            } else {
                String::new()
            };
            if let Err(err) = self.backend.remove_torrent(&handle) {
                // Still open over the new folder: keep it, but stopped.
                let message = format!("could not save the new location ({e}){left}; {err}");
                let job = self.jobs.get_mut(id).expect("checked above");
                job.state = JobState::Paused;
                job.error = Some(message.clone());
                job.disk.start_when_checked = false;
                return Err(EngineError::Refused(message));
            }
            let job = self.jobs.get_mut(id).expect("checked above");
            (
                job.output_dir,
                job.folder,
                job.layout,
                job.disk,
                job.state,
                job.stats,
                job.finished_on_load,
                job.completed_at,
            ) = before;
            job.handle = None;
            job.checking = false;
            return Err(EngineError::Refused(format!(
                "could not save the new location, the torrent stays where it was: {e}{left}"
            )));
        }
        self.pending_only.remove(id);
        self.pending_priorities.remove(id);
        self.applied_limits.remove(id);
        if found {
            self.push_completion(id, 0, true);
        }
        self.rebalance();
        Ok(())
    }

    /// In the order the queue serves them.
    pub fn jobs(&self) -> Vec<Job> {
        let checking_files = self.busy.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.ranked()
            .iter()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                let live = matches!(job.state, JobState::Active | JobState::Done);
                // The check may be over since those numbers were taken.
                let fresh = job.handle.as_ref().filter(|_| job.checking);
                let fresh = fresh.map(|h| self.backend.snapshot(h));
                let checking =
                    job.state == JobState::Active && fresh.as_ref().is_some_and(|s| s.checking);
                let stats = fresh.as_ref().map_or(&job.stats, |s| &s.stats);
                // Missing files are not progress, whatever was saved.
                let held = job.disk.hold.is_some();
                let progress = if held {
                    0.0
                } else if job.finished_on_load {
                    100.0
                } else if stats.size_bytes == 0 {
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
                let busy = checking_files.as_ref() == Some(id);
                let (state, error) = if busy {
                    (JobState::Checking, Some("Checking files".to_owned()))
                } else if let Some(hold) = &job.disk.hold {
                    let (state, text) = hold_status(hold, &self.content_dir(id));
                    (state, Some(text))
                } else if job.disk.unchecked && job.state != JobState::Paused {
                    (JobState::Checking, Some("Checking files".to_owned()))
                } else if checking {
                    (JobState::Checking, job.error.clone())
                } else if job.state == JobState::Paused
                    && job.error.is_none()
                    && (!self.network_open() || self.metered_hold)
                    && self.vpn_paused.contains(id)
                {
                    let why = if self.network_open() {
                        METERED_WAITING
                    } else {
                        VPN_WAITING
                    };
                    (job.state, Some(why.to_owned()))
                } else {
                    (job.state, job.error.clone())
                };
                let stalled = (state == JobState::Active
                    && self.stall_after > 0
                    && job.idle_secs >= self.stall_after)
                    .then(|| Stalled {
                        secs: job.idle_secs,
                        reason: stall_reason(stats),
                    });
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
                    error,
                    uploaded_total: job.uploaded_total,
                    downloaded_bytes: if held { 0 } else { stats.downloaded_bytes },
                    fetched_bytes: job.fetched_total,
                    ratio,
                    added_at: job.added_at,
                    stalled,
                    priority: job.priority,
                })
            })
            .collect()
    }

    /// What the unfinished downloads still have to write, for the disk space
    /// forecast. Paused ones are left out: they do not go on by themselves.
    /// Takes `self` mutably because the size of a queued torrent is looked up
    /// once and kept.
    pub fn space_needs(&mut self) -> Vec<SpaceNeed> {
        let wanted = |job: &Job| match job.state {
            JobState::Queued | JobState::Checking => true,
            JobState::Active => job.progress < 100.0,
            JobState::Paused => job.waits_for_vpn() && job.progress < 100.0,
            _ => false,
        };
        let jobs = self.jobs().into_iter().filter(wanted);
        let save_path = self.effective_output_dir("");
        jobs.map(|job| {
            let entry = &self.jobs[&job.id];
            let base = match entry.output_dir.as_str() {
                "" => &save_path,
                dir => dir,
            };
            let dir = std::path::PathBuf::from(content_dir(base, &entry.folder));
            let remaining = if let Some(handle) = entry.handle.clone() {
                self.files_left(&job.id, &handle, &dir)
            } else {
                if entry.stats.size_bytes == 0 {
                    self.restore_stats(&job.id);
                }
                let stats = &self.jobs[&job.id].stats;
                match stats.size_bytes {
                    0 => Remaining::Unknown,
                    size => Remaining::Bytes(size.saturating_sub(stats.downloaded_bytes)),
                }
            };
            SpaceNeed {
                name: job.name,
                dir,
                remaining,
            }
        })
        .collect()
    }

    fn files_left(&self, id: &str, handle: &B::Handle, dir: &std::path::Path) -> Remaining {
        let Some(files) = self.backend.file_list(handle) else {
            return Remaining::Unknown;
        };
        let selected = self.selection(id);
        let progress = &self.jobs[id].disk.progress;
        let files = files
            .into_iter()
            .filter(|f| selected.as_ref().is_none_or(|s| s.contains(&f.index)))
            .map(|f| NeedFile {
                path: dir.join(&f.path),
                len: f.len,
                have: progress.get(f.index).copied().unwrap_or(0),
            })
            .collect();
        Remaining::Files(files)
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
