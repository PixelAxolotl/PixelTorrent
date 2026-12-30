use crate::engine::{AddOptions, Engine, EngineError, Job, JobDetails, JobState, RememberSource};
use crate::qbimport::{scan_backup_dir, ImportEntry, ImportPlan, Severity};
use crate::quality_presets::{
    ConfirmResult, PendingPresetChange, PendingRepair, PresetError, QualityPreset,
    RepairConfirmResult,
};
use crate::rules::{DownloadRule, FacetFilter, FacetOptions, SimpleFacets};
use crate::series::{BatchPolicy, QualityProfile, Series};
use crate::store::{
    series_id_for, CachedEntry, ContentLayout, Feed, Settings, Store, StoreError, UiPrefs,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CmdError {
    pub code: String,
    pub message: String,
}

impl CmdError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
    }
}

impl From<EngineError> for CmdError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::UnknownId(_) => CmdError::new("not_found", e.to_string()),
            EngineError::Duplicate(_) => CmdError::new("duplicate", e.to_string()),
            EngineError::NotReady(_) => CmdError::new("not_ready", e.to_string()),
            EngineError::Backend(_) => CmdError::new("backend_fail", e.to_string()),
            EngineError::Refused(_) => CmdError::new("refused", e.to_string()),
            EngineError::NetworkDown => CmdError::new("network_down", e.to_string()),
            EngineError::BadResume(_) | EngineError::Store(_) => {
                CmdError::new("store_fail", e.to_string())
            }
        }
    }
}

impl From<StoreError> for CmdError {
    fn from(e: StoreError) -> Self {
        CmdError::new("store_fail", e.to_string())
    }
}

impl From<PresetError> for CmdError {
    fn from(e: PresetError) -> Self {
        match e {
            PresetError::Store(inner) => CmdError::from(inner),
            PresetError::EmptyName
            | PresetError::DuplicateName(_)
            | PresetError::Damaged { .. }
            | PresetError::PutBackFailed { .. } => CmdError::new("bad_preset", e.to_string()),
            PresetError::NotFound(_) | PresetError::SeriesNotFound(_) => {
                CmdError::new("not_found", e.to_string())
            }
        }
    }
}

impl From<crate::store::EpisodeHistoryWriteError> for CmdError {
    fn from(e: crate::store::EpisodeHistoryWriteError) -> Self {
        CmdError::new("history_fail", e.to_string())
    }
}

fn bad_magnet(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_magnet", msg)
}

fn bad_file(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_file", msg)
}

fn bad_url(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_url", msg)
}

/// Human label for a Settings field in validation errors.
fn field_label(field: &str) -> &str {
    match field {
        "poll-secs" | "poll_secs" => "Check feeds every",
        "save_path" => "Default save path",
        "down-cap" | "down_cap_kbps" => "Download limit",
        "up-cap" | "up_cap_kbps" => "Upload limit",
        "alt-down-cap" | "alt_down_cap_kbps" => "Reduced mode download limit",
        "alt-up-cap" | "alt_up_cap_kbps" => "Reduced mode upload limit",
        "per-torrent-cap" | "per_torrent_cap" => "Peer connections per torrent",
        "total-cap" | "total_cap" => "Total peer connections",
        "max-active" | "max_active" => "Active downloads",
        "share-ratio" | "share_ratio" => "Seed ratio goal",
        "seed-time" | "seed_time_mins" => "Seed time goal",
        "listen_port" => "Listen port",
        "tracker-interval" | "tracker_interval_secs" => "Tracker interval",
        "blocklist_url" => "Blocklist URL",
        "blocklist_path" => "Blocklist file or URL",
        "blocklist" => "Blocklist",
        "proxy_url" => "Proxy",
        "vpn_adapter" => "VPN adapter",
        "geoip_db_path" => "GeoIP database path",
        "tracker_list_url" => "Tracker list URL",
        other => other,
    }
}

fn bad_settings(field: &str, msg: &str) -> CmdError {
    CmdError::new("bad_settings", format!("{}: {msg}", field_label(field)))
}

/// http(s) URL with a non-empty host.
fn http_url_ok(s: &str) -> bool {
    let Ok(url) = url::Url::parse(s.trim()) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| !host.is_empty())
}

/// Whether `link` is a magnet rather than an address to download from.
pub fn is_magnet(link: &str) -> bool {
    let scheme = link.get(.."magnet:".len());
    scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("magnet:"))
}

/// Whether `text` starts like a usable magnet link. The parameters of one come in any
/// order, so the hash is not always first.
pub fn is_magnet_link(text: &str) -> bool {
    let start = text.get(.."magnet:?".len());
    start.is_some_and(|start| start.eq_ignore_ascii_case("magnet:?"))
}

/// Most files a magnet link may choose with `so=`.
const MAX_MAGNET_FILES: usize = 100_000;

/// Read a magnet link. The engine turns a file range such as `so=0-99999999999`
/// into a list of every number in it, which takes all memory, so a link with
/// one is refused before it gets there.
pub fn parse_magnet(link: &str) -> Result<librqbit::Magnet, String> {
    let url = url::Url::parse(link).map_err(|e| e.to_string())?;
    let mut files = 0usize;
    for (_, value) in url.query_pairs().filter(|(key, _)| key == "so") {
        for part in value.split(',') {
            let ends = part.split_once('-').unwrap_or((part, part));
            if let (Ok(first), Ok(last)) = (ends.0.parse::<usize>(), ends.1.parse::<usize>()) {
                files = files.saturating_add(last.saturating_sub(first).saturating_add(1));
            }
        }
    }
    if files > MAX_MAGNET_FILES {
        return Err("the link chooses too many files".to_owned());
    }
    librqbit::Magnet::parse(link).map_err(|e| e.to_string())
}

/// What was typed or pasted into the add box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddInput {
    Magnet(String),
    /// The web address of a .torrent file.
    Web(String),
}

/// Read the add box: a magnet link, the address of a .torrent file, or only an
/// info hash (40 hexadecimal digits, or 32 of base32).
pub fn read_add_input(text: &str) -> AddInput {
    let text = text.trim();
    let hex = text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit());
    let base32 = text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || (b'2'..=b'7').contains(&b));
    if hex || base32 {
        AddInput::Magnet(format!("magnet:?xt=urn:btih:{text}"))
    } else if http_url_ok(text) {
        AddInput::Web(text.to_owned())
    } else {
        AddInput::Magnet(text.to_owned())
    }
}

pub fn decode_magnet(link: &str) -> Result<(String, Option<String>), CmdError> {
    let link = link.trim();
    if !is_magnet_link(link) {
        return Err(bad_magnet("link must start with magnet:?"));
    }
    let magnet = parse_magnet(link).map_err(|_| bad_magnet("unparseable magnet link"))?;
    match magnet_id(&magnet) {
        Some(id) => Ok((id, magnet.name)),
        None => Err(bad_magnet("magnet has no info hash")),
    }
}

/// The id a magnet's torrent is known by: the v1 (`btih`) hash, or for a
/// v2-only link the truncated `btmh` hash, as the engine does it.
pub fn magnet_id(magnet: &librqbit::Magnet) -> Option<String> {
    magnet
        .as_id20()
        .or_else(|| magnet.as_id32().map(|v2| v2.truncate_for_dht()))
        .map(|id| id.as_string())
}

/// `xt` parameters naming the torrent in `bytes`, if it is the one with `id`.
fn magnet_topics(bytes: &[u8], id: &str) -> Option<String> {
    let meta = librqbit::torrent_from_bytes(bytes).ok()?;
    if !crate::peersession::names_torrent(&meta, id) {
        return None;
    }
    let v1 = meta.info.data.pieces.is_some();
    let v1 = v1.then(|| format!("xt=urn:btih:{}", meta.info_hash.as_string()));
    let v2 = meta
        .info_hash_v2
        .map(|hash| format!("xt=urn:btmh:1220{}", hash.as_string()));
    Some(v1.into_iter().chain(v2).collect::<Vec<_>>().join("&"))
}

fn intake_name(raw: Option<String>, fallback: &str) -> Result<String, String> {
    let cleaned = match raw {
        Some(name) => {
            let mapped: String = name
                .chars()
                .map(|c| if c == '/' || c == '\\' { '_' } else { c })
                .collect();
            let trimmed = mapped.trim();
            if trimmed.is_empty() {
                fallback.to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        None => fallback.to_owned(),
    };
    if cleaned == "." || cleaned == ".." {
        return Err("name must not be . or ..".to_owned());
    }
    Ok(cleaned)
}

/// Automated and manual download target: explicit override, else the
/// Settings default. `last_used_dir` is only a dialog convenience.
pub fn resolve_save_dir(settings: &Settings, override_dir: Option<&str>) -> String {
    match override_dir {
        Some(dir) if !dir.trim().is_empty() => dir.to_owned(),
        _ => settings.save_path.clone(),
    }
}

/// Folder the Add dialog opens in: the last folder used there, else default.
pub fn dialog_start_dir(settings: &Settings) -> String {
    if settings.last_used_dir.trim().is_empty() {
        settings.save_path.clone()
    } else {
        settings.last_used_dir.clone()
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode a magnet `dn=` value or URL segment. Trailing or malformed
/// escapes (`%`, `%4`) are kept literally and never index past the end.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One-line display name for the add window: file name, magnet dn=, or truncated hash.
pub fn add_summary(source: &str, is_file: bool) -> String {
    let text = if is_file {
        source
            .rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or(source)
            .to_owned()
    } else {
        let dn = source.split('&').find_map(|p| p.strip_prefix("dn="));
        let base = dn.unwrap_or(source);
        let decoded = percent_decode(&base.replace('+', " "));
        if decoded.chars().count() > 80 {
            format!("{}…", decoded.chars().take(80).collect::<String>())
        } else {
            decoded
        }
    };
    text.chars().take(120).collect()
}

/// File-name part of a .torrent URL, used as the add-window label for search hits.
pub fn torrent_name_from_url(link: &str) -> String {
    let no_query = link.split(['?', '#']).next().unwrap_or(link);
    let segment = no_query.rsplit('/').next().unwrap_or("");
    let decoded = percent_decode(segment);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        "download.torrent".to_owned()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// What to call a downloaded .torrent in the Add window: the torrent's own
/// name, or the file name in its address (often just "download.php").
pub fn torrent_label(link: &str, bytes: &[u8]) -> String {
    let meta = librqbit::torrent_from_bytes(bytes).ok();
    let name = meta.and_then(|meta| Some(meta.info.data.name.as_ref()?.to_string()));
    match name {
        Some(name) if !name.trim().is_empty() => name.trim().chars().take(120).collect(),
        _ => torrent_name_from_url(link),
    }
}

/// The status line while a .torrent file is downloaded.
pub const FETCHING_TORRENT: &str = "fetching torrent…";

/// Checked file indices, high priority first, filename order inside each class.
/// Priority values: 2 = high, 1 = normal, 0 = low.
pub fn priority_order(
    files: &[crate::peersession::ListedFile],
    checked: &[bool],
    priority: &[u8],
) -> Vec<usize> {
    let mut ids: Vec<usize> = checked
        .iter()
        .enumerate()
        .filter(|(_, c)| **c)
        .map(|(i, _)| i)
        .collect();
    ids.sort_by(|a, b| {
        let pa = priority.get(*a).copied().unwrap_or(1);
        let pb = priority.get(*b).copied().unwrap_or(1);
        pb.cmp(&pa)
            .then_with(|| files[*a].path.cmp(&files[*b].path))
    });
    ids
}

/// The levels that make `priority_order` give this order again, as only the
/// order is saved. Within one level files go by name, so a step back in the
/// names is where the next level starts.
pub fn priority_levels(
    files: &[crate::peersession::ListedFile],
    checked: &[bool],
    order: &[usize],
) -> Vec<u8> {
    let mut levels = vec![1; files.len()];
    let known = |i: &usize| *i < files.len() && checked.get(*i).copied().unwrap_or(false);
    let order: Vec<usize> = order.iter().copied().filter(known).collect();
    let runs: Vec<&[usize]> = order
        .chunk_by(|a, b| files[*a].path <= files[*b].path)
        .collect();
    let of_runs: &[u8] = match runs.as_slice() {
        // Either a few files were raised or a few were lowered.
        [first, second] if first.len() <= second.len() => &[2, 1],
        [_, _] => &[1, 0],
        [_, _, _] => &[2, 1, 0],
        _ => &[],
    };
    for (run, level) in runs.iter().zip(of_runs) {
        for i in *run {
            levels[*i] = *level;
        }
    }
    levels
}

/// Options for a new add chosen in the file-selection page. Everything
/// checked means all files; priorities only when one differs from normal.
pub fn staged_add_options(
    files: &[crate::peersession::ListedFile],
    checked: &[bool],
    priority: &[u8],
    paused: bool,
) -> AddOptions {
    let only: HashSet<usize> = checked
        .iter()
        .enumerate()
        .filter(|(_, c)| **c)
        .map(|(i, _)| i)
        .collect();
    let select_all = only.len() == files.len();
    AddOptions {
        paused,
        only_files: (!select_all).then_some(only),
        priorities: priority
            .iter()
            .any(|p| *p != 1)
            .then(|| priority_order(files, checked, priority)),
        // Placeholder: the Add dialog always overwrites this with the
        // chosen layout before committing.
        layout: ContentLayout::Subfolder,
        ..Default::default()
    }
}

/// Global default layout for adds that bypass the Add dialog (RSS
/// auto-download, manual feed downloads). Unreadable settings fall back to
/// the historical behavior.
pub fn default_layout(store: &Store) -> ContentLayout {
    store
        .load_settings()
        .map(|s| s.ui.layout())
        .unwrap_or_default()
}

/// Raw text fields from the settings page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsInput {
    pub poll_secs: String,
    pub save_path: String,
    pub down_cap: String,
    pub up_cap: String,
    pub alt_down_cap: String,
    pub alt_up_cap: String,
    pub speed_reduced: bool,
    pub per_torrent_cap: String,
    pub total_cap: String,
    pub max_active: String,
    pub share_ratio: String,
    pub seed_time_mins: String,
    pub seed_remove: bool,
    pub listen_enabled: bool,
    pub listen_port: String,
    pub upnp: bool,
    pub ipv4_only: bool,
    pub utp_enabled: bool,
    pub dht_enabled: bool,
    pub lsd_enabled: bool,
    pub disable_trackers: bool,
    pub tracker_interval_secs: String,
    pub blocklist_url: String,
    pub start_paused: bool,
    pub tracker_url: String,
    pub content_layout: String,
    pub natpmp_enabled: bool,
    pub proxy_url: String,
    pub proxy_all: bool,
    pub vpn_only: bool,
    pub vpn_adapter: String,
    pub vpn_pause_feeds: bool,
    pub blocklist_enabled: bool,
    pub blocklist_path: String,
    pub geoip_enabled: bool,
    pub geoip_db_path: String,
}

/// Live caps for the current speed mode: reduced preset when active.
pub fn effective_caps(settings: &Settings) -> (u32, u32) {
    let caps = if settings.is_reduced() {
        (settings.alt_down_cap_kbps, settings.alt_up_cap_kbps)
    } else {
        (settings.down_cap_kbps, settings.up_cap_kbps)
    };
    for_network(settings, caps)
}

/// `caps`, held to the Reduced limits while a metered network asks for that.
pub fn for_network(settings: &Settings, caps: (u32, u32)) -> (u32, u32) {
    if !crate::metered::reducing() {
        return caps;
    }
    let reduced = (settings.alt_down_cap_kbps, settings.alt_up_cap_kbps);
    crate::metered::lower(caps, reduced)
}

/// Flip the Normal/Reduced speed mode and persist it; a temporary Reduced mode
/// ends and goes back to Normal. Takes the store guard
/// so load-flip-save is atomic; persists directly without full settings
/// validation so a legacy out-of-range field cannot block the pill toggle.
/// Callers apply the returned caps to the backend.
pub fn toggle_speed_mode(
    store: impl std::ops::Deref<Target = Store>,
) -> Result<Settings, CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.speed_reduced = !settings.is_reduced();
    settings.reduced_until = 0;
    store.save_settings(&settings).map_err(CmdError::from)?;
    Ok(settings)
}

/// Choose Normal or Reduced until it is changed again, which also ends a
/// temporary Reduced mode.
pub fn set_speed_mode(store: &Store, reduced: bool) -> Result<Settings, CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    if (settings.speed_reduced, settings.reduced_until) != (reduced, 0) {
        settings.speed_reduced = reduced;
        settings.reduced_until = 0;
        store.save_settings(&settings).map_err(CmdError::from)?;
    }
    Ok(settings)
}

/// The next time the clock shows `text`, given as "HH:MM".
pub fn next_time_of_day(text: &str, now: u64) -> Result<u64, CmdError> {
    let Some(minute) = crate::automation::parse_hhmm(text) else {
        return Err(CmdError::new(
            "bad_time",
            "Enter the time as HH:MM, for example 21:30",
        ));
    };
    Ok(crate::automation::next_local_time(now, minute))
}

/// Use the Reduced limits, saved as typed, until the Unix time `end`.
/// Afterwards the schedule or the Normal limits apply, also when Reduced mode
/// was switched on before.
pub fn reduce_for_a_while(
    store: &Store,
    end: u64,
    alt_down: &str,
    alt_up: &str,
) -> Result<Settings, CmdError> {
    let parse = |field: &str, v: &str| -> Result<u32, CmdError> {
        v.trim()
            .parse()
            .map_err(|_| bad_settings(field, "must be a number"))
    };
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.alt_down_cap_kbps = parse("alt-down-cap", alt_down)?;
    settings.alt_up_cap_kbps = parse("alt-up-cap", alt_up)?;
    if (settings.alt_down_cap_kbps, settings.alt_up_cap_kbps) == (0, 0) {
        return Err(CmdError::new(
            "no_reduced_limit",
            "Set a Reduced download or upload limit first: both are 0, which means no limit",
        ));
    }
    settings.speed_reduced = false;
    settings.reduced_until = end;
    save_settings(store, &settings)?;
    Ok(settings)
}

/// Forget a temporary Reduced mode that is over. The caller applies the limits
/// that count now.
pub fn end_temporary_limits(store: &Store, now: u64) -> Result<(), CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    if settings.reduced_until == 0 || settings.temporary_until(now).is_some() {
        return Ok(());
    }
    settings.reduced_until = 0;
    store.save_settings(&settings).map_err(CmdError::from)
}

/// Parse the settings form over the stored settings, validate, persist, and
/// apply the live effects (speed caps, peer caps, seeding goals, per-add
/// tracker options). Session-level fields (listener, DHT, blocklist) apply
/// after restart. Errors leave the stored settings untouched.
pub fn apply_settings<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    store: &Store,
    input: &SettingsInput,
) -> Result<Settings, CmdError> {
    let parse_u64 = |field: &str, v: &str| -> Result<u64, CmdError> {
        v.trim()
            .parse()
            .map_err(|_| bad_settings(field, "must be a number"))
    };
    let parse_u32 = |field: &str, v: &str| -> Result<u32, CmdError> {
        v.trim()
            .parse()
            .map_err(|_| bad_settings(field, "must be a number"))
    };
    let parse_f32 = |field: &str, v: &str| -> Result<f32, CmdError> {
        v.trim()
            .parse()
            .map_err(|_| bad_settings(field, "must be a number"))
    };
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.poll_secs = parse_u64("poll-secs", &input.poll_secs)?;
    settings.save_path = input.save_path.clone();
    settings.down_cap_kbps = parse_u32("down-cap", &input.down_cap)?;
    settings.up_cap_kbps = parse_u32("up-cap", &input.up_cap)?;
    settings.alt_down_cap_kbps = parse_u32("alt-down-cap", &input.alt_down_cap)?;
    settings.alt_up_cap_kbps = parse_u32("alt-up-cap", &input.alt_up_cap)?;
    settings.speed_reduced = input.speed_reduced;
    settings.per_torrent_cap = parse_u32("per-torrent-cap", &input.per_torrent_cap)?;
    settings.total_cap = parse_u32("total-cap", &input.total_cap)?;
    settings.max_active = parse_u32("max-active", &input.max_active)?;
    settings.share_ratio = parse_f32("share-ratio", &input.share_ratio)?;
    settings.seed_time_mins = parse_u64("seed-time", &input.seed_time_mins)?;
    settings.seed_remove = input.seed_remove;
    settings.enable_incoming = input.listen_enabled;
    settings.listen_port = input
        .listen_port
        .trim()
        .parse::<u16>()
        .map_err(|_| bad_settings("listen_port", "must be a port number (0 = auto)"))?;
    settings.upnp = input.upnp;
    settings.ipv4_only = input.ipv4_only;
    settings.utp_enabled = input.utp_enabled;
    settings.dht_enabled = input.dht_enabled;
    settings.lsd_enabled = input.lsd_enabled;
    settings.disable_trackers = input.disable_trackers;
    settings.tracker_interval_secs = parse_u64("tracker-interval", &input.tracker_interval_secs)?;
    settings.natpmp_enabled = input.natpmp_enabled;
    settings.proxy_url = input.proxy_url.trim().to_owned();
    settings.proxy_all = input.proxy_all;
    settings.vpn_only = input.vpn_only;
    settings.vpn_adapter = input.vpn_adapter.trim().to_owned();
    settings.vpn_pause_feeds = input.vpn_pause_feeds;
    settings.blocklist_enabled = input.blocklist_enabled;
    settings.blocklist_path = input.blocklist_path.trim().to_owned();
    settings.blocklist_url = input.blocklist_url.trim().to_owned();
    settings.geoip_enabled = input.geoip_enabled;
    settings.geoip_db_path = input.geoip_db_path.trim().to_owned();
    settings.start_paused = input.start_paused;
    let tracker_url = input.tracker_url.trim().to_owned();
    if settings.tracker_list_url != tracker_url {
        settings.trackers_updated_at = 0;
        settings.trackers_retry_at = 0;
        settings.trackers_failures = 0;
    }
    settings.tracker_list_url = tracker_url;
    settings
        .ui
        .set_layout(ContentLayout::from_key(&input.content_layout));
    save_settings(store, &settings)?;
    let (down, up) = effective_caps(&settings);
    engine.backend().apply_caps(down, up);
    engine
        .backend()
        .set_tracker_add_options(settings.disable_trackers, settings.tracker_interval_secs);
    engine.set_caps(crate::engine::EngineCaps {
        per_torrent: settings.per_torrent_cap,
        total: settings.total_cap,
        max_active: settings.max_active,
    });
    engine.set_seeding(
        settings.share_ratio,
        settings.seed_time_mins.saturating_mul(60),
        settings.seed_remove,
    );
    Ok(settings)
}

/// The "skip these files" and metered network settings.
pub struct ExtrasInput {
    pub skip_samples: bool,
    pub skip_extras: bool,
    pub skip_extensions: String,
    pub metered: crate::metered::Action,
    /// The Reduced limits as the form shows them, saved after this.
    pub alt_down_cap: String,
    pub alt_up_cap: String,
}

pub fn apply_extras(store: &Store, input: &ExtrasInput) -> Result<Settings, CmdError> {
    let unlimited = |v: &str| v.trim().parse::<u32>() == Ok(0);
    if input.metered == crate::metered::Action::Reduce
        && unlimited(&input.alt_down_cap)
        && unlimited(&input.alt_up_cap)
    {
        return Err(CmdError::new(
            "no_reduced_limit",
            "Set a Reduced download or upload limit first: both are 0, which means no limit",
        ));
    }
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.file_skip = crate::file_presets::FileSkip {
        samples: input.skip_samples,
        extras: input.skip_extras,
        extensions: input.skip_extensions.trim().to_owned(),
    };
    settings.metered_action = input.metered.as_key().to_owned();
    store.save_settings(&settings).map_err(CmdError::from)?;
    Ok(settings)
}

/// Save the Normal/Reduced presets edited in the speed popup. The current
/// mode is untouched; callers apply `effective_caps` of the result.
pub fn save_speed_presets(
    store: &Store,
    normal_down: &str,
    normal_up: &str,
    alt_down: &str,
    alt_up: &str,
) -> Result<Settings, CmdError> {
    let parse = |field: &str, v: &str| -> Result<u32, CmdError> {
        v.trim()
            .parse()
            .map_err(|_| bad_settings(field, "must be a number"))
    };
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.down_cap_kbps = parse("down-cap", normal_down)?;
    settings.up_cap_kbps = parse("up-cap", normal_up)?;
    settings.alt_down_cap_kbps = parse("alt-down-cap", alt_down)?;
    settings.alt_up_cap_kbps = parse("alt-up-cap", alt_up)?;
    save_settings(store, &settings)?;
    Ok(settings)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedAdd {
    Single {
        id: String,
    },
    PickFiles {
        id: String,
        files: Vec<crate::peersession::ListedFile>,
    },
}

fn check_duplicate<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    if engine.jobs().iter().any(|j| j.id == id) {
        return Err(CmdError::new("duplicate", "already in list"));
    }
    Ok(())
}

/// The job a `btmh`-only magnet made for this hybrid torrent, listed under
/// its truncated v2 hash.
fn v2_job<B: crate::engine::Backend, T>(
    engine: &Engine<B>,
    meta: &librqbit::TorrentMetaV1<T>,
) -> Option<String> {
    let id = meta.info_hash_v2?.truncate_for_dht().as_string();
    check_duplicate(engine, &id).is_err().then_some(id)
}

pub fn stage_torrent_bytes<B: crate::engine::Backend>(
    engine: &Engine<B>,
    bytes: &[u8],
) -> Result<StagedAdd, CmdError> {
    let meta =
        librqbit::torrent_from_bytes(bytes).map_err(|_| bad_file("invalid .torrent data"))?;
    let id = meta.info_hash.as_string();
    check_duplicate(engine, &id)?;
    if v2_job(engine, &meta).is_some() {
        return Err(CmdError::new("duplicate", "already in list"));
    }
    let files = crate::peersession::list_files_from_bytes(bytes).map_err(bad_file)?;
    if files.len() > 1 {
        Ok(StagedAdd::PickFiles { id, files })
    } else {
        Ok(StagedAdd::Single { id })
    }
}

/// Commit .torrent bytes with start options (paused, file selection,
/// priorities) that take effect at add time.
pub fn commit_torrent_bytes_with<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
    opts: AddOptions,
) -> Result<String, CmdError> {
    add_torrent_bytes_with(engine, bytes, save_dir, opts)
}

pub fn commit_torrent_bytes<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
    only: Option<HashSet<usize>>,
    layout: ContentLayout,
) -> Result<String, CmdError> {
    let opts = AddOptions {
        only_files: only.filter(|set| !set.is_empty()),
        layout,
        ..Default::default()
    };
    commit_torrent_bytes_with(engine, bytes, save_dir, opts)
}

/// The job that already has a magnet's torrent. A hybrid torrent has two
/// hashes and a job is listed under one of them, so what is known of each job's
/// torrent is asked too.
pub fn job_of_magnet<B: crate::engine::Backend>(engine: &Engine<B>, link: &str) -> Option<String> {
    let magnet = parse_magnet(link).ok()?;
    let v2 = magnet.as_id32().map(|v2| v2.truncate_for_dht());
    let ids: Vec<String> = magnet
        .as_id20()
        .into_iter()
        .chain(v2)
        .map(|id| id.as_string())
        .collect();
    let jobs = engine.jobs();
    let listed = jobs.iter().find(|j| ids.contains(&j.id));
    let found = listed.or_else(|| {
        jobs.iter().find(|j| {
            let torrent = engine.torrent_of(&j.id);
            let meta = torrent
                .as_deref()
                .and_then(|bytes| librqbit::torrent_from_bytes(bytes).ok());
            meta.is_some_and(|meta| {
                ids.iter()
                    .any(|id| crate::peersession::names_torrent(&meta, id))
            })
        })
    });
    found.map(|j| j.id.clone())
}

pub fn check_magnet_new<B: crate::engine::Backend>(
    engine: &Engine<B>,
    link: &str,
) -> Result<String, CmdError> {
    let (id, _) = decode_magnet(link)?;
    if job_of_magnet(engine, link).is_some() {
        return Err(CmdError::new("duplicate", "already in list"));
    }
    Ok(id)
}

pub fn add_magnet_with<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    link: &str,
    save_dir: &str,
    opts: AddOptions,
) -> Result<String, CmdError> {
    let (id, name) = decode_magnet(link)?;
    if let Some(there) = job_of_magnet(engine, link) {
        return Ok(there);
    }
    let name = intake_name(name, &id).map_err(bad_magnet)?;
    match engine.add_with_options(id.clone(), name, save_dir.to_owned(), opts) {
        Ok(()) => Ok(id),
        Err(EngineError::Duplicate(_)) => Ok(id),
        Err(e) => Err(e.into()),
    }
}

pub fn add_magnet<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    link: &str,
    save_dir: &str,
    layout: ContentLayout,
) -> Result<String, CmdError> {
    add_magnet_with(
        engine,
        link,
        save_dir,
        AddOptions {
            layout,
            ..Default::default()
        },
    )
}

pub fn add_file<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    path: &str,
    save_dir: &str,
    layout: ContentLayout,
) -> Result<String, CmdError> {
    if !path.ends_with(".torrent") {
        return Err(bad_file("file must end with .torrent"));
    }
    let bytes = std::fs::read(path).map_err(|_| bad_file("unreadable .torrent file"))?;
    add_torrent_bytes(engine, &bytes, save_dir, layout)
}

pub fn add_torrent_bytes<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
    layout: ContentLayout,
) -> Result<String, CmdError> {
    add_torrent_bytes_with(
        engine,
        bytes,
        save_dir,
        AddOptions {
            layout,
            ..Default::default()
        },
    )
}

fn add_torrent_bytes_with<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
    opts: AddOptions,
) -> Result<String, CmdError> {
    let meta =
        librqbit::torrent_from_bytes(bytes).map_err(|_| bad_file("invalid .torrent data"))?;
    if let Some(there) = v2_job(engine, &meta) {
        return Ok(there);
    }
    let id = meta.info_hash.as_string();
    let raw_name = meta
        .info
        .data
        .name
        .as_ref()
        .and_then(|b| std::str::from_utf8(b.as_ref()).ok())
        .map(str::to_owned);
    let name = intake_name(raw_name, &id).map_err(bad_file)?;
    match engine.add_with_options(id.clone(), name, save_dir.to_owned(), opts) {
        Ok(()) => Ok(id),
        Err(EngineError::Duplicate(_)) => Ok(id),
        Err(e) => Err(e.into()),
    }
}

pub fn pause_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    engine.pause(id).map_err(CmdError::from)
}

pub fn resume_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    refuse_missing(engine, id)?;
    engine.allow_on_metered(id);
    engine.resume(id).map_err(CmdError::from)
}

/// A torrent with missing files does not start; say why instead of nothing.
fn refuse_missing<B: crate::engine::Backend>(engine: &Engine<B>, id: &str) -> Result<(), CmdError> {
    if engine.is_missing_files(id) {
        engine.ensure_not_held(id)?;
    }
    Ok(())
}

pub fn remove_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    delete_data: bool,
) -> Result<(), CmdError> {
    engine.remove(id, delete_data)?;
    Ok(())
}

/// Confirmation title for the shared removal dialog: name one torrent, else count.
pub fn remove_title(names: &[String]) -> String {
    if names.len() == 1 && !names[0].trim().is_empty() {
        format!("Remove \"{}\"?", names[0])
    } else if names.len() == 1 {
        "Remove 1 torrent?".to_owned()
    } else {
        format!("Remove {} torrents?", names.len())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkStatusCounts {
    pub total: usize,
    pub startable: usize,
    pub stoppable: usize,
}

pub fn bulk_status_counts(jobs: &[Job], ids: &[String]) -> BulkStatusCounts {
    let mut counts = BulkStatusCounts::default();
    for id in ids {
        let Some(job) = jobs.iter().find(|j| &j.id == id) else {
            continue;
        };
        counts.total += 1;
        if job.can_start() {
            counts.startable += 1;
        }
        if job.can_stop() {
            counts.stoppable += 1;
        }
    }
    counts
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkOutcome {
    pub changed: usize,
    pub errors: Vec<CmdError>,
}

pub fn pause_jobs<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    ids: &[String],
) -> BulkOutcome {
    let mut outcome = BulkOutcome::default();
    for id in ids {
        match pause_job(engine, id) {
            Ok(()) => outcome.changed += 1,
            Err(e) => outcome.errors.push(e),
        }
    }
    outcome
}

pub fn resume_jobs<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    ids: &[String],
) -> BulkOutcome {
    let mut outcome = BulkOutcome::default();
    for id in ids {
        match resume_job(engine, id) {
            Ok(()) => outcome.changed += 1,
            Err(e) => outcome.errors.push(e),
        }
    }
    outcome
}

pub fn list_jobs<B: crate::engine::Backend>(engine: &Engine<B>) -> Result<Vec<Job>, CmdError> {
    Ok(engine.jobs())
}

/// Library filter chosen in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    All,
    Downloading,
    /// Unfinished and stopped by the user.
    Paused,
    Seeding,
    Finished,
    Attention,
}

impl StatusFilter {
    /// Accepts the current keys and the ones older settings files saved.
    pub fn from_key(key: &str) -> Self {
        match key {
            "downloading" | "active" | "checking" | "queued" => Self::Downloading,
            "paused" => Self::Paused,
            "seeding" | "done" => Self::Seeding,
            "finished" => Self::Finished,
            "attention" | "error" => Self::Attention,
            _ => Self::All,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Seeding => "seeding",
            Self::Finished => "finished",
            Self::Attention => "attention",
        }
    }

    /// The sidebar group a job belongs to. Every job is in exactly one.
    pub fn of(job: &Job) -> Self {
        match job.state {
            JobState::Error | JobState::Missing | JobState::PartlyMissing => Self::Attention,
            JobState::Done => Self::Seeding,
            JobState::Active if job.progress >= 100.0 => Self::Seeding,
            // All there but waiting its turn, or for the VPN: nothing to download.
            JobState::Queued if job.progress >= 100.0 => Self::Finished,
            _ if job.is_finished() => Self::Finished,
            JobState::Paused => Self::Paused,
            _ => Self::Downloading,
        }
    }
}
/// Column or preset used to order the torrent table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortField {
    Queue,
    Name,
    Status,
    Size,
    Progress,
    DownSpeed,
    UpSpeed,
    Peers,
    Eta,
    Ratio,
    Added,
}

impl SortField {
    pub fn from_key(key: &str) -> Self {
        match key {
            "name" => Self::Name,
            "status" => Self::Status,
            "size" => Self::Size,
            "progress" => Self::Progress,
            "down" => Self::DownSpeed,
            "up" => Self::UpSpeed,
            "peers" => Self::Peers,
            "eta" => Self::Eta,
            "ratio" => Self::Ratio,
            "added" => Self::Added,
            _ => Self::Queue,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Name => "name",
            Self::Status => "status",
            Self::Size => "size",
            Self::Progress => "progress",
            Self::DownSpeed => "down",
            Self::UpSpeed => "up",
            Self::Peers => "peers",
            Self::Eta => "eta",
            Self::Ratio => "ratio",
            Self::Added => "added",
        }
    }

    /// Direction picked when switching to this field: biggest/fastest first,
    /// alphabetical or queue order first for text-like fields.
    pub fn default_desc(self) -> bool {
        matches!(
            self,
            Self::Size
                | Self::Progress
                | Self::DownSpeed
                | Self::UpSpeed
                | Self::Peers
                | Self::Ratio
                | Self::Added
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub all: usize,
    pub downloading: usize,
    pub paused: usize,
    pub seeding: usize,
    pub finished: usize,
    pub attention: usize,
}
fn state_rank(state: JobState) -> u8 {
    match state {
        JobState::Active => 0,
        JobState::Checking => 1,
        JobState::Queued => 2,
        JobState::Paused => 3,
        JobState::Error | JobState::Missing | JobState::PartlyMissing => 4,
        JobState::Done => 5,
    }
}

pub fn status_counts(jobs: &[Job]) -> StatusCounts {
    let mut counts = StatusCounts {
        all: jobs.len(),
        ..Default::default()
    };
    for job in jobs {
        match StatusFilter::of(job) {
            StatusFilter::All => {}
            StatusFilter::Downloading => counts.downloading += 1,
            StatusFilter::Paused => counts.paused += 1,
            StatusFilter::Seeding => counts.seeding += 1,
            StatusFilter::Finished => counts.finished += 1,
            StatusFilter::Attention => counts.attention += 1,
        }
    }
    counts
}

fn matches_status(job: &Job, status: StatusFilter) -> bool {
    status == StatusFilter::All || StatusFilter::of(job) == status
}
fn compare_eta(a: Option<u64>, b: Option<u64>, desc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(x), Some(y)) => {
            let ord = x.cmp(&y);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        // Jobs without an ETA always sink to the bottom.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Whether a torrent answers to the text in the filter box: every word is in
/// its name, in any order, or the text is the start of its info hash.
fn matches_text(job: &Job, name: &str, shown: &str, needle: &str) -> bool {
    let mut words = needle.split_whitespace();
    // Shorter hex text ("bad", "1080") is far more likely part of a name.
    let hash = needle.trim();
    words.all(|word| shown.contains(word) || name.contains(word))
        || (hash.len() >= 8 && job.id.starts_with(hash))
}

/// Filter and order a job snapshot for the torrent table.
pub fn query_jobs(
    jobs: &[Job],
    text_filter: &str,
    status: StatusFilter,
    sort_by: SortField,
    desc: bool,
) -> Vec<Job> {
    use std::cmp::Ordering;
    let needle = text_filter.to_lowercase();
    // The list shows the short name, so it is what sorts. Both lowercase
    // names are made once per job, not once per comparison.
    let mut keyed: Vec<(String, String, Job)> = jobs
        .iter()
        .filter(|j| matches_status(j, status))
        .filter_map(|j| {
            let shown = crate::release::display_name(&j.name).to_lowercase();
            let name = j.name.to_lowercase();
            (needle.is_empty() || matches_text(j, &name, &shown, &needle))
                .then(|| (shown, name, j.clone()))
        })
        .collect();
    if sort_by == SortField::Queue {
        if desc {
            keyed.reverse();
        }
        return keyed.into_iter().map(|(_, _, j)| j).collect();
    }
    keyed.sort_by(|(shown_a, name_a, a), (shown_b, name_b, b)| {
        let primary = match sort_by {
            SortField::Queue => Ordering::Equal,
            SortField::Name => shown_a.cmp(shown_b),
            SortField::Status => state_rank(a.state).cmp(&state_rank(b.state)),
            SortField::Size => a.size_bytes.cmp(&b.size_bytes),
            SortField::Progress => a.progress.total_cmp(&b.progress),
            SortField::DownSpeed => a.down_speed.cmp(&b.down_speed),
            SortField::UpSpeed => a.up_speed.cmp(&b.up_speed),
            SortField::Peers => a.peers.cmp(&b.peers),
            SortField::Eta => compare_eta(a.eta_secs, b.eta_secs, desc),
            SortField::Ratio => a.ratio.total_cmp(&b.ratio),
            SortField::Added => a.added_at.cmp(&b.added_at),
        };
        let oriented = if sort_by == SortField::Eta || !desc {
            primary
        } else {
            primary.reverse()
        };
        oriented
            .then_with(|| shown_a.cmp(shown_b))
            .then_with(|| name_a.cmp(name_b))
            .then_with(|| a.id.cmp(&b.id))
    });
    keyed.into_iter().map(|(_, _, j)| j).collect()
}

/// Persist UI preferences without touching the rest of the settings.
pub fn save_ui_prefs(store: &Store, prefs: UiPrefs) -> Result<UiPrefs, CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    settings.ui = prefs.clone();
    store.save_settings(&settings).map_err(CmdError::from)?;
    Ok(prefs)
}

/// "1 feed", "3 feeds".
pub fn feed_count(count: usize) -> String {
    format!("{count} feed{}", if count == 1 { "" } else { "s" })
}

/// Status line once a refresh the user asked for has ended.
pub fn refresh_result(feeds: usize, failed: usize) -> String {
    match failed {
        0 => "Feeds updated".to_owned(),
        _ => format!("{failed} of {} failed to update", feed_count(feeds)),
    }
}

/// The waiting text of a refresh the user asked for.
pub const REFRESHING_FEEDS: &str = "refreshing feeds...";

/// Who may write the status line when a feed poll ends.
#[derive(Debug, Default)]
pub struct RefreshStatus {
    asked: u64,
    written: String,
}

impl RefreshStatus {
    /// The id of a new manual refresh.
    pub fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    /// The new status line, or `None` to leave it. `request` is the manual
    /// refresh this poll answers; `others` are notices that are not the poll's.
    /// Errors not shown here are already in the log.
    pub fn after_poll(
        &mut self,
        current: &str,
        request: Option<u64>,
        result: Option<String>,
        errors: Vec<String>,
        others: Vec<String>,
    ) -> Option<String> {
        let mut lines = if request == Some(self.asked) && current == REFRESHING_FEEDS {
            result.into_iter().chain(errors).collect()
        } else if current.is_empty() || current == self.written {
            errors
        } else {
            Vec::new()
        };
        let from_poll = !lines.is_empty();
        lines.extend(others);
        let text = (!lines.is_empty()).then(|| lines.join(" | "))?;
        if from_poll {
            self.written = text.clone();
        }
        Some(text)
    }
}

/// How many messages without a saved note wait at most.
const HELD_MAX: usize = 8;

/// Status lines for a window nobody can see now: locked, minimised or in the
/// tray. They wait until it is on screen.
#[derive(Default)]
pub struct HeldMessages {
    /// Each with the saved note that tells it again at the next start.
    messages: Vec<(String, Option<PathBuf>)>,
    dropped: usize,
    /// What `show` gave last.
    shown: String,
}

impl HeldMessages {
    pub fn hold(&mut self, text: impl Into<String>) {
        let text = text.into();
        if text.is_empty() || self.messages.iter().any(|(held, _)| *held == text) {
            return;
        }
        self.messages.push((text, None));
        let mut plain = self
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.1.is_none());
        let oldest = plain.next().map(|(at, _)| at);
        if let (Some(at), true) = (oldest, plain.count() >= HELD_MAX) {
            self.messages.remove(at);
            self.dropped += 1;
        }
    }

    pub fn hold_removal(&mut self, report: RemovalReport) {
        if let Some(text) = report.text() {
            self.messages.push((text, report.note));
        }
    }

    pub fn hold_notes(&mut self, notes: Vec<(PathBuf, String)>) {
        let notes = notes.into_iter().map(|(path, text)| (text, Some(path)));
        self.messages.extend(notes);
    }

    /// The window locks and its status line is cleared: a message still there may
    /// have come up just now, so it waits again.
    pub fn hold_again(&mut self, status: &str) {
        if status == self.shown {
            self.hold(status);
        }
    }

    /// All of it, once `on_screen`: only then the saved notes are done with.
    pub fn show(&mut self, on_screen: bool) -> Option<String> {
        if !on_screen || self.messages.is_empty() {
            return None;
        }
        let mut lines = Vec::new();
        for (text, note) in self.messages.drain(..) {
            forget_note(note.as_deref());
            lines.push(text);
        }
        match std::mem::take(&mut self.dropped) {
            0 => {}
            n => lines.push(format!("{n} older messages are not shown.")),
        }
        self.shown = lines.join("\n");
        Some(self.shown.clone())
    }
}

/// A size as the torrent list shows it.
pub fn format_size(bytes: u64) -> String {
    const GB: u64 = 1_073_741_824;
    const MB: u64 = 1_048_576;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= 1024 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Speed text shared by the table and the tray tooltip.
pub fn format_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec >= 1_048_576 {
        format!("{:.1} MB/s", bytes_per_sec as f64 / 1_048_576.0)
    } else if bytes_per_sec >= 1024 {
        format!("{:.0} kB/s", bytes_per_sec as f64 / 1024.0)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

fn paused_unfinished(job: &Job) -> bool {
    job.is_user_paused() && !job.is_finished()
}

/// Whether the selection shows as paused: something is selected and the user
/// paused all of it. What the VPN or a metered network holds does not count.
pub fn all_user_paused<'a>(chosen: impl IntoIterator<Item = Option<&'a Job>>) -> bool {
    let mut chosen = chosen.into_iter().peekable();
    chosen.peek().is_some() && chosen.all(|job| job.is_some_and(Job::is_user_paused))
}

/// What "Pause all" pauses: running work, and what the VPN paused (which
/// would otherwise start again by itself).
fn pause_all_applies(job: &Job) -> bool {
    job.can_stop() && !(job.waits_for_vpn() && job.is_finished())
}

/// True when there is something paused and nothing runnable left to pause.
pub fn all_jobs_paused(jobs: &[Job]) -> bool {
    jobs.iter().any(paused_unfinished) && !jobs.iter().any(pause_all_applies)
}

/// Download and upload rate of all torrents together, in bytes per second. The
/// ones that only seed count too.
pub fn total_speeds(jobs: &[Job]) -> (u64, u64) {
    jobs.iter()
        .filter(|j| j.is_live())
        .fold((0, 0), |(down, up), j| {
            (down + j.down_speed, up + j.up_speed)
        })
}

/// Tray tooltip: "Paused" when the unfinished work is paused, otherwise live
/// totals of every torrent (or just the app name when there are no jobs).
pub fn tray_tooltip(jobs: &[Job]) -> String {
    if jobs.is_empty() {
        return "PixelTorrent".to_owned();
    }
    if all_jobs_paused(jobs) {
        return "PixelTorrent — Paused".to_owned();
    }
    let (down, up) = total_speeds(jobs);
    format!(
        "PixelTorrent — ↓ {} · ↑ {}",
        format_speed(down),
        format_speed(up)
    )
}

/// Tray "Pause all"/"Resume all": pause active and queued jobs, or resume
/// every paused job when nothing runnable remains. One torrent that refuses
/// (its files are being moved, say) does not hold up the others; the first
/// refusal is returned at the end.
pub fn toggle_pause_all<B: crate::engine::Backend>(engine: &mut Engine<B>) -> Result<(), CmdError> {
    let jobs = engine.jobs();
    let mut result = Ok(());
    if all_jobs_paused(&jobs) {
        for job in jobs.iter().filter(|j| paused_unfinished(j)) {
            engine.allow_on_metered(&job.id);
            let resumed = engine.resume(&job.id).map_err(CmdError::from);
            result = result.and(resumed);
        }
    } else {
        for job in jobs.iter().filter(|j| pause_all_applies(j)) {
            let paused = engine.pause(&job.id).map_err(CmdError::from);
            result = result.and(paused);
        }
    }
    result
}

#[derive(Clone, Copy)]
struct ColumnSpec {
    key: &'static str,
    header: &'static str,
    default: i32,
    min: i32,
    max: i32,
}

const COLUMN_SPECS: [ColumnSpec; 9] = [
    ColumnSpec {
        key: "status",
        header: "STATUS",
        default: 64,
        min: 48,
        max: 110,
    },
    ColumnSpec {
        key: "progress",
        header: "PROGRESS",
        default: 88,
        min: 88,
        max: 110,
    },
    ColumnSpec {
        key: "size",
        header: "SIZE",
        default: 56,
        min: 48,
        max: 96,
    },
    ColumnSpec {
        key: "down",
        header: "DOWN",
        default: 62,
        min: 52,
        max: 104,
    },
    ColumnSpec {
        key: "up",
        header: "UP",
        default: 58,
        min: 48,
        max: 104,
    },
    ColumnSpec {
        key: "peers",
        header: "PEERS",
        default: 42,
        min: 42,
        max: 76,
    },
    ColumnSpec {
        key: "eta",
        header: "ETA",
        default: 54,
        min: 48,
        max: 84,
    },
    ColumnSpec {
        key: "ratio",
        header: "RATIO",
        default: 42,
        min: 42,
        max: 72,
    },
    ColumnSpec {
        key: "added",
        header: "ADDED",
        default: 78,
        min: 64,
        max: 108,
    },
];

fn column_visible(prefs: &UiPrefs, key: &str) -> Option<bool> {
    Some(match key {
        "status" => prefs.show_status,
        "progress" => prefs.show_progress,
        "size" => prefs.show_size,
        "down" => prefs.show_down,
        "up" => prefs.show_up,
        "peers" => prefs.show_peers,
        "eta" => prefs.show_eta,
        "ratio" => prefs.show_ratio,
        "added" => prefs.show_added,
        _ => return None,
    })
}

/// Keys of the optional columns, in their default order.
pub fn column_keys() -> impl Iterator<Item = &'static str> {
    COLUMN_SPECS.iter().map(|spec| spec.key)
}

/// Number of optional columns currently visible (NAME is always shown).
pub fn visible_column_count(prefs: &UiPrefs) -> usize {
    COLUMN_SPECS
        .iter()
        .filter(|c| column_visible(prefs, c.key).unwrap_or(false))
        .count()
}

/// Set one column's visibility, refusing to hide the last visible column.
/// Returns false for unknown keys and refused hides.
pub fn set_column_visible(prefs: &mut UiPrefs, key: &str, visible: bool) -> bool {
    let Some(current) = column_visible(prefs, key) else {
        return false;
    };
    if !visible && current && visible_column_count(prefs) <= 1 {
        return false;
    }
    match key {
        "status" => prefs.show_status = visible,
        "progress" => prefs.show_progress = visible,
        "size" => prefs.show_size = visible,
        "down" => prefs.show_down = visible,
        "up" => prefs.show_up = visible,
        "peers" => prefs.show_peers = visible,
        "eta" => prefs.show_eta = visible,
        "ratio" => prefs.show_ratio = visible,
        "added" => prefs.show_added = visible,
        _ => return false,
    }
    true
}

/// Keep known columns in saved order, then append any missing columns in default order.
fn column_order(prefs: &UiPrefs) -> Vec<&'static str> {
    let defaults: Vec<_> = std::iter::once("name")
        .chain(COLUMN_SPECS.iter().map(|spec| spec.key))
        .collect();
    let mut order = Vec::with_capacity(defaults.len());
    for key in prefs
        .col_order
        .iter()
        .map(String::as_str)
        .chain(defaults.iter().copied())
    {
        if let Some(&known) = defaults.iter().find(|&&known| known == key) {
            if !order.contains(&known) {
                order.push(known);
            }
        }
    }
    order
}

pub fn visible_columns(prefs: &UiPrefs) -> Vec<(&'static str, &'static str, i32)> {
    let widths = resolve_column_widths(prefs);
    column_order(prefs)
        .into_iter()
        .filter_map(|key| {
            if key == "name" {
                return Some((key, "NAME", 0));
            }
            let spec = COLUMN_SPECS.iter().find(|spec| spec.key == key)?;
            column_visible(prefs, key)
                .filter(|&visible| visible)
                .map(|_| (key, spec.header, widths[key]))
        })
        .collect()
}

/// Move a visible column to the target's slot, preserving the order of the other columns.
pub fn move_column(prefs: &mut UiPrefs, source: &str, target: &str) -> bool {
    let mut order = column_order(prefs);
    let Some(from) = order.iter().position(|&key| key == source) else {
        return false;
    };
    let Some(to) = order.iter().position(|&key| key == target) else {
        return false;
    };
    if from == to {
        return false;
    }
    let key = order.remove(from);
    order.insert(to, key);
    prefs.col_order = order.into_iter().map(str::to_owned).collect();
    true
}

/// Stored widths merged with defaults and clamped to each column's range.
pub fn resolve_column_widths(prefs: &UiPrefs) -> BTreeMap<String, i32> {
    COLUMN_SPECS
        .iter()
        .map(|spec| {
            let raw = prefs
                .col_widths
                .get(spec.key)
                .copied()
                .unwrap_or(spec.default);
            (spec.key.to_owned(), raw.clamp(spec.min, spec.max))
        })
        .collect()
}

fn column_fmt_size(bytes: u64) -> String {
    const GB: u64 = 1_073_741_824;
    const MB: u64 = 1_048_576;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= 1024 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn column_fmt_eta(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

fn column_cell_text(key: &str, job: &Job) -> String {
    let active = job.state == JobState::Active;
    match key {
        "status" => match job.state {
            JobState::Queued => "queued",
            JobState::Active => "active",
            JobState::Checking => "checking",
            JobState::Paused => "paused",
            JobState::Done => "done",
            JobState::Error => "error",
            JobState::Missing => "missing files",
            JobState::PartlyMissing => "partly missing",
        }
        .to_owned(),
        "progress" => format!("{:.1}%", job.progress),
        "size" if job.size_bytes > 0 => column_fmt_size(job.size_bytes),
        "down" if active => format_speed(job.down_speed),
        "up" if job.is_live() => format_speed(job.up_speed),
        "peers" if job.is_live() => job.peers.to_string(),
        "eta" if active => job
            .eta_secs
            .map(column_fmt_eta)
            .unwrap_or_else(|| "—".to_owned()),
        "ratio" if job.size_bytes > 0 => format!("{:.2}", job.ratio),
        "added" if job.added_at > 0 => "0000-00-00".to_owned(),
        _ => "—".to_owned(),
    }
}

/// Estimate column widths from header and cell text lengths (about 7px per
/// character plus padding), clamped per column. PROGRESS reserves room for
/// the bar and percentage label and never drops below 88px.
pub fn autofit_column_widths(jobs: &[Job]) -> BTreeMap<String, i32> {
    COLUMN_SPECS
        .iter()
        .map(|spec| {
            let header_chars = spec.header.chars().count();
            let cell_chars = jobs
                .iter()
                .map(|j| column_cell_text(spec.key, j).chars().count())
                .max()
                .unwrap_or(0);
            let mut width = header_chars.max(cell_chars) as i32 * 7 + 14;
            if spec.key == "progress" {
                width = width.max(42 + cell_chars as i32 * 7 + 4);
            }
            (spec.key.to_owned(), width.clamp(spec.min, spec.max))
        })
        .collect()
}

/// Restore default column visibility, widths and order, keeping all other prefs.
pub fn reset_columns(prefs: &mut UiPrefs) {
    let defaults = UiPrefs::default();
    prefs.show_status = defaults.show_status;
    prefs.show_progress = defaults.show_progress;
    prefs.show_size = defaults.show_size;
    prefs.show_down = defaults.show_down;
    prefs.show_up = defaults.show_up;
    prefs.show_peers = defaults.show_peers;
    prefs.show_eta = defaults.show_eta;
    prefs.show_ratio = defaults.show_ratio;
    prefs.show_added = defaults.show_added;
    prefs.col_widths.clear();
    prefs.col_order.clear();
}

pub fn details_job<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<JobDetails, CmdError> {
    engine.details(id).map_err(CmdError::from)
}

/// What the row "Copy" menu can put on the clipboard for one job.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyFields {
    pub name: String,
    pub info_hash: String,
    pub magnet: String,
    pub content_path: String,
}

/// Percent-encode a magnet `dn` value (UTF-8, unreserved characters kept).
fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Copyable values for one job: its name, info hash, magnet link and content
/// path. Empty strings mean the value is unavailable.
pub fn copy_fields<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<CopyFields, CmdError> {
    let job = engine
        .jobs()
        .into_iter()
        .find(|j| j.id == id)
        .ok_or_else(|| CmdError::new("not_found", format!("no torrent with id {id}")))?;
    let magnet = engine.source_magnet(id).unwrap_or_else(|| {
        // A v2-only id is a truncated hash, so the torrent says what it is.
        let topics = engine
            .torrent_of(id)
            .and_then(|bytes| magnet_topics(&bytes, id))
            .unwrap_or_else(|| format!("xt=urn:btih:{id}"));
        if job.name.is_empty() {
            format!("magnet:?{topics}")
        } else {
            format!("magnet:?{topics}&dn={}", encode_component(&job.name))
        }
    });
    Ok(CopyFields {
        name: job.name,
        info_hash: id.to_owned(),
        magnet,
        content_path: engine.content_dir(id).to_string_lossy().into_owned(),
    })
}

pub fn is_video_path(path: &Path) -> bool {
    crate::history::is_video_file(path)
}

/// One row of a show's episode download history, for the Episodes dialog.
/// Dates stay as Unix seconds; the UI formats them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EpisodeHistoryRow {
    pub episode_keys: Vec<String>,
    pub release_title: String,
    pub group: String,
    pub quality: String,
    pub added_at: u64,
    pub completed_at: Option<u64>,
    pub location: String,
    pub presence_label: String,
    pub presence_key: String,
    pub can_open: bool,
    pub open_path: String,
    pub open_reveal: bool,
    pub job_id: String,
    pub upgraded: bool,
    pub can_locate: bool,
    /// Where the tidy library has it, when a file is still there.
    pub library_label: String,
    pub library_open: String,
}

/// History rows for one show, newest first. Checks the filesystem for each
/// record, so callers must not run this on the UI thread.
pub fn episode_history_rows(
    store: &Store,
    series_id: &str,
) -> Result<Vec<EpisodeHistoryRow>, CmdError> {
    use crate::store::EpisodeHistoryEntry;
    let owned: Vec<crate::history::EpisodeRecord> = match store.episode_history_entry() {
        EpisodeHistoryEntry::Loaded(history) => {
            history.for_series(series_id).into_iter().cloned().collect()
        }
        EpisodeHistoryEntry::Missing => Vec::new(),
        EpisodeHistoryEntry::Unreadable(e) => return Err(e.into()),
    };
    Ok(episode_history_rows_from(&owned))
}

/// Rows from an owned record snapshot, in the given (newest-first) order.
/// Does file checks, so callers must not run this on the UI thread; taking
/// an owned snapshot lets them release the engine/store locks first.
pub fn episode_history_rows_from(
    records: &[crate::history::EpisodeRecord],
) -> Vec<EpisodeHistoryRow> {
    episode_history_rows_from_with_probe(records, &|| {})
}

/// `episode_history_rows_from` with a probe invoked once per record before
/// its file checks (test hook proving the checks run lock-free).
pub fn episode_history_rows_from_with_probe(
    records: &[crate::history::EpisodeRecord],
    probe: &(dyn Fn() + Send + Sync),
) -> Vec<EpisodeHistoryRow> {
    use crate::history::Presence;
    let rows = records
        .iter()
        .map(|record| {
            probe();
            let mut presence = record.presence();
            // The file found may be the one an unfinished attempt is writing.
            if matches!(presence, Presence::Found | Presence::PartiallyFound)
                && records.iter().any(|r| {
                    r.completed_at.is_none()
                        && r.same_download(record)
                        && r.location == record.location
                })
            {
                presence = Presence::Unknown;
            }
            let mut open_path = record.location.clone().unwrap_or_default();
            let mut open_reveal = false;
            if let Some(files) = &record.video_files {
                if let Some(first) = files.iter().find(|f| Path::new(f).is_file()) {
                    open_path = first.clone();
                    open_reveal = true;
                }
            }
            let in_library: Vec<&String> = record
                .library_files
                .iter()
                .filter(|f| Path::new(f).is_file())
                .collect();
            let library_label = match in_library[..] {
                [] => String::new(),
                [file] => format!("In the library: {file}"),
                [file, ..] => format!("In the library: {file} and {} more", in_library.len() - 1),
            };
            let library_open = in_library.first().map(|f| (*f).clone()).unwrap_or_default();
            EpisodeHistoryRow {
                library_label,
                library_open,
                episode_keys: record.episode_keys.clone(),
                release_title: record.release_title.clone(),
                group: record.group.clone(),
                quality: record.quality_text(),
                added_at: record.added_at,
                completed_at: record.completed_at,
                location: record.location.clone().unwrap_or_default(),
                presence_label: presence.label().to_owned(),
                presence_key: presence.key().to_owned(),
                can_open: matches!(presence, Presence::Found | Presence::PartiallyFound)
                    && !open_path.is_empty(),
                open_path,
                open_reveal,
                job_id: record.job_id.clone(),
                upgraded: record.upgraded,
                can_locate: presence == Presence::NotFound && !record.job_id.is_empty(),
            }
        })
        .collect();
    rows
}

/// Note a job's location built from an explicit relative file list, as one
/// history transaction. Used after a move, where the job may have no backend
/// handle left to re-list files from, so the caller passes the pre-move list.
/// Returns whether the stored history changed.
pub fn note_job_location_at(
    store: &Store,
    id: &str,
    content_dir: &Path,
    rel_files: &[String],
) -> Result<bool, CmdError> {
    if content_dir.as_os_str().is_empty() {
        return Ok(false);
    }
    let video_files = crate::history::video_file_paths(content_dir, rel_files);
    let video_ref = if video_files.is_empty() {
        None
    } else {
        Some(video_files.as_slice())
    };
    Ok(crate::history::EpisodeHistory::note_location(
        store,
        id,
        Some(&content_dir.to_string_lossy()),
        video_ref,
    )?)
}

/// Outcome of capturing history locations before a job removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreRemovalHistory {
    /// Locations were noted (or there was nothing to note).
    Noted,
    /// The history file is already unreadable, so nothing could be noted;
    /// the removal may proceed, but the caller must tell the user.
    Unreadable,
}

/// Capture the current location, video files and any persisted completion
/// time for jobs about to be removed, as one history transaction. A save
/// failure other than an already-unreadable history is an error, so the
/// caller can keep the jobs and tell the user.
pub fn note_locations_before_removal<B: crate::engine::Backend>(
    engine: &Engine<B>,
    store: &Store,
    ids: &[String],
) -> Result<PreRemovalHistory, CmdError> {
    struct Snapshot {
        id: String,
        completed_at: Option<u64>,
        done: bool,
        content_dir: String,
        video_files: Vec<String>,
    }
    let mut snapshots = Vec::new();
    for id in ids {
        let Some(snap) = engine.history_snapshot(id) else {
            continue;
        };
        if snap.content_dir.as_os_str().is_empty() {
            continue;
        }
        snapshots.push(Snapshot {
            id: id.clone(),
            completed_at: snap.completed_at,
            done: snap.done,
            content_dir: snap.content_dir.to_string_lossy().into_owned(),
            video_files: crate::history::video_file_paths(&snap.content_dir, &snap.files),
        });
    }
    // Torrents removed before finishing are marked in the same
    // transaction, so the Missing list can tell them from old downloads
    // whose completion was simply never recorded.
    let mut incomplete: Vec<String> = Vec::new();
    for id in ids {
        let done = snapshots
            .iter()
            .find(|s| &s.id == id)
            .map(|s| s.done)
            .or_else(|| {
                engine
                    .jobs()
                    .iter()
                    .find(|j| &j.id == id)
                    .map(|j| j.state == JobState::Done)
            });
        if done == Some(false) {
            incomplete.push(id.clone());
        }
    }
    if snapshots.is_empty() && incomplete.is_empty() {
        return Ok(PreRemovalHistory::Noted);
    }
    // Unfinished tracked torrents may have no unfinished history row yet:
    // record their tracked episodes per show and job so the mark has
    // somewhere to live (one torrent can serve several shows). The mark
    // covers the union of tracking shows and shows with an unfinished
    // history row for the job.
    let mut seeds: Vec<crate::history::EpisodeRecord> = Vec::new();
    let mut incomplete_pairs: Vec<(String, String)> = Vec::new();
    if !incomplete.is_empty() {
        let series_list = store.load_series().unwrap_or_default();
        let history_pairs: Vec<(String, String)> = match store.episode_history_entry() {
            crate::store::EpisodeHistoryEntry::Loaded(h) => h
                .records
                .iter()
                .filter(|r| r.completed_at.is_none() && incomplete.contains(&r.job_id))
                .map(|r| (r.series_id.clone(), r.job_id.clone()))
                .collect(),
            _ => Vec::new(),
        };
        for s in &series_list {
            for id in &incomplete {
                let mut keys = Vec::new();
                let mut seed: Option<crate::history::EpisodeRecord> = None;
                for (k, st) in &s.episodes {
                    if &st.job_id == id {
                        keys.push(k.clone());
                        if seed.is_none() {
                            let snap = snapshots.iter().find(|sn| &sn.id == id);
                            seed = Some(crate::history::EpisodeRecord {
                                series_id: s.id.clone(),
                                series_title: s.title.clone(),
                                episode_keys: Vec::new(),
                                job_id: id.clone(),
                                release_title: st.title.clone(),
                                group: st.group.clone(),
                                resolution: st.resolution.clone(),
                                quality_rank: st.quality_rank,
                                video_codec: st.video_codec.clone(),
                                added_at: st.added_at,
                                completed_at: None,
                                location: snap.map(|sn| sn.content_dir.clone()),
                                video_files: snap.and_then(|sn| {
                                    (!sn.video_files.is_empty()).then(|| sn.video_files.clone())
                                }),
                                library_files: Vec::new(),
                                upgraded: st.upgraded,
                                removed_incomplete: true,
                            });
                        } else if let Some(sd) = &mut seed {
                            sd.upgraded |= st.upgraded;
                        }
                    }
                }
                if keys.is_empty() {
                    continue;
                }
                incomplete_pairs.push((s.id.clone(), id.clone()));
                if let Some(mut sd) = seed {
                    sd.episode_keys = keys;
                    seeds.push(sd);
                }
            }
        }
        for pair in history_pairs {
            if !incomplete_pairs.contains(&pair) {
                incomplete_pairs.push(pair);
            }
        }
    }
    match crate::history::EpisodeHistory::transact_history(store, |history| {
        let mut changed = false;
        for seed in &seeds {
            changed |= history.record_download(seed.clone());
        }
        for snap in &snapshots {
            let video_ref = if snap.video_files.is_empty() {
                None
            } else {
                Some(snap.video_files.as_slice())
            };
            changed |= if snap.done {
                history.mark_completed(
                    &snap.id,
                    snap.completed_at,
                    Some(&snap.content_dir),
                    video_ref,
                )
            } else {
                history.update_location(&snap.id, Some(&snap.content_dir), video_ref)
            };
        }
        for (series_id, id) in &incomplete_pairs {
            changed |= history.mark_removed_incomplete(series_id, id);
        }
        changed
    }) {
        Ok(_) => Ok(PreRemovalHistory::Noted),
        // Cannot read history at all (corrupt or I/O): remove and warn.
        Err(crate::store::EpisodeHistoryWriteError::Unreadable(_)) => {
            Ok(PreRemovalHistory::Unreadable)
        }
        // History was readable but could not be saved: keep the jobs.
        Err(crate::store::EpisodeHistoryWriteError::Save(e)) => Err(e.into()),
    }
}

/// The user-facing warning for a pre-removal history outcome, if any.
pub fn pre_removal_history_notice(outcome: &PreRemovalHistory) -> Option<String> {
    match outcome {
        PreRemovalHistory::Noted => None,
        PreRemovalHistory::Unreadable => Some(
            "Episode download history is unreadable, so recent locations were not saved."
                .to_owned(),
        ),
    }
}

/// Apply one poll's own episode-history records and notes onto the latest
/// stored history, in one transaction. Nothing is seeded here: seeding
/// from a poll-start snapshot would resurrect records a restore replaced
/// and could shadow this poll's real records with seeded duplicates.
pub fn apply_poll_episode_history(
    store: &Store,
    records: &[crate::history::EpisodeRecord],
    notes: &[crate::history::HistoryNote],
) -> Result<(), CmdError> {
    if records.is_empty() && notes.is_empty() {
        return Ok(());
    }
    crate::history::EpisodeHistory::transact_history(store, |history| {
        let mut changed = false;
        for record in records {
            changed |= history.record_download(record.clone());
        }
        for note in notes {
            changed |= note.apply(history);
        }
        changed
    })?;
    Ok(())
}

/// Refresh one show's history from jobs still in the queue: locations for
/// jobs that exist, and completion time plus location for jobs already
/// done. Saves only when something changed. Does file checks, so callers
/// must not run this on the UI thread.
pub fn sync_series_history<B: crate::engine::Backend>(
    engine: &Engine<B>,
    store: &Store,
    series_id: &str,
) -> Result<(), CmdError> {
    let series_list = store.load_series()?;
    // Job ids to refresh: from the stored history, or from an in-memory
    // seed when the file is missing. Seeding into the file itself happens
    // only in the transaction below, and only when it was missing there.
    let job_ids: Vec<String> = match store.episode_history_entry() {
        crate::store::EpisodeHistoryEntry::Loaded(history) => history
            .for_series(series_id)
            .into_iter()
            .map(|r| r.job_id.clone())
            .collect(),
        crate::store::EpisodeHistoryEntry::Missing => {
            let mut history = crate::history::EpisodeHistory::default();
            history.seed_from_series(&series_list);
            history
                .for_series(series_id)
                .into_iter()
                .map(|r| r.job_id.clone())
                .collect()
        }
        crate::store::EpisodeHistoryEntry::Unreadable(e) => return Err(e.into()),
    };
    // Gather engine snapshots first, then apply them onto the latest stored
    // history in one transaction, so changes noted meanwhile survive.
    struct Snapshot {
        job_id: String,
        done: bool,
        completed_at: Option<u64>,
        content_dir: String,
        video_files: Vec<String>,
    }
    let mut snapshots = Vec::new();
    for job_id in job_ids {
        let Some(snap) = engine.history_snapshot(&job_id) else {
            continue;
        };
        if snap.content_dir.as_os_str().is_empty() {
            continue;
        }
        snapshots.push(Snapshot {
            job_id,
            // Done, or a stored completion time on a restored/paused job.
            done: snap.done,
            completed_at: snap.completed_at,
            content_dir: snap.content_dir.to_string_lossy().into_owned(),
            video_files: crate::history::video_file_paths(&snap.content_dir, &snap.files),
        });
    }
    // Seed only when the file was missing, decided inside the locked
    // transaction: seeding a loaded history could resurrect records a
    // restore deliberately left out.
    store.transact_episode_history_entry(|history, was_missing| {
        let mut changed = was_missing && history.seed_from_series(&series_list);
        for snap in &snapshots {
            let video_ref = if snap.video_files.is_empty() {
                None
            } else {
                Some(snap.video_files.as_slice())
            };
            changed |= if snap.done {
                history.mark_completed(
                    &snap.job_id,
                    snap.completed_at,
                    Some(&snap.content_dir),
                    video_ref,
                )
            } else {
                history.update_location(&snap.job_id, Some(&snap.content_dir), video_ref)
            };
        }
        changed
    })?;
    Ok(())
}

/// What the episode-history dialog shows after its load/snapshot step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeHistoryDialogData {
    pub title: String,
    /// Owned record snapshot taken under the locks; file checks on these
    /// run after the caller releases them.
    pub records: Vec<crate::history::EpisodeRecord>,
    pub sync_warning: Option<String>,
    pub recovery_warning: Option<String>,
}

/// The dialog thread's load sequence: sync the show's history, then take
/// an owned record snapshot. Callers must pass engine/store refs whose
/// locks they hold, and drop them before the file checks in
/// `episode_history_rows_from`. Does no file checks itself.
pub fn episode_history_dialog_snapshot<B: crate::engine::Backend>(
    engine: &Engine<B>,
    store: &Store,
    series_id: &str,
) -> Result<EpisodeHistoryDialogData, CmdError> {
    let sync_warning = match sync_series_history(engine, store, series_id) {
        Ok(()) => None,
        Err(e) => {
            log::warn!("episode history sync for {series_id}: {}", e.message);
            Some(format!(
                "Episode history could not be refreshed: {}",
                e.message
            ))
        }
    };
    let title = store
        .load_series()
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|s| s.id == series_id)
                .map(|s| s.title)
        })
        .unwrap_or_else(|| series_id.to_owned());
    let load = store.episode_history_load();
    let records = match load.entry {
        crate::store::EpisodeHistoryEntry::Loaded(history) => history
            .for_series(series_id)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>(),
        crate::store::EpisodeHistoryEntry::Missing => Vec::new(),
        crate::store::EpisodeHistoryEntry::Unreadable(e) => return Err(e.into()),
    };
    Ok(EpisodeHistoryDialogData {
        title,
        records,
        sync_warning,
        recovery_warning: load.recovery_warning,
    })
}

/// The whole dialog load as one sequence: run `take_snapshot` (which locks,
/// snapshots and drops its locks), then build rows with file checks. The
/// probe runs inside the checks, after the snapshot locks are gone.
pub fn episode_history_dialog_rows_with_probe(
    take_snapshot: impl FnOnce() -> Result<EpisodeHistoryDialogData, CmdError>,
    probe: &(dyn Fn() + Send + Sync),
) -> Result<(EpisodeHistoryDialogData, Vec<EpisodeHistoryRow>), CmdError> {
    let data = take_snapshot()?;
    let rows = episode_history_rows_from_with_probe(&data.records, probe);
    Ok((data, rows))
}

/// Note history locations for jobs about to be removed, then remove them:
/// the one decision `confirm_remove` makes. A history save failure (after
/// a successful read) is an error and removes nothing; unreadable history
/// removes with a warning. Per-job removal errors are collected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalReport {
    /// How many torrents left the list.
    pub removed: usize,
    /// One for each torrent that is still in the list.
    pub errors: Vec<CmdError>,
    /// What went wrong for torrents that did leave it.
    pub problems: Vec<CmdError>,
    pub history_notice: Option<String>,
    /// What stayed on disk although its torrent was removed with its data.
    pub notices: Vec<String>,
    /// Says the same at the next start, until it was on screen.
    note: Option<std::path::PathBuf>,
}

impl RemovalReport {
    /// What the user should know, if anything.
    pub fn text(&self) -> Option<String> {
        let mut summary = match self.errors.first() {
            _ if self.removed + self.errors.len() > 1 => {
                Some(bulk_summary("Removed", self.removed, &self.errors))
            }
            Some(e) => Some(format!("Not removed: {}", e.message)),
            None => (!self.problems.is_empty()).then(|| "Removed".to_owned()),
        };
        if let (Some(text), Some(first)) = (&mut summary, self.problems.first()) {
            let but = if self.errors.is_empty() {
                ", but"
            } else {
                ". Also:"
            };
            text.push_str(&format!("{but} {}", first.message));
            if self.problems.len() > 1 {
                let more = self.problems.len() - 1;
                text.push_str(&format!(" ({more} more in the log)"));
            }
        }
        // Kept files and the history warning must survive any removal errors.
        let parts = summary.iter().chain(&self.notices);
        let parts: Vec<&str> = parts
            .chain(&self.history_notice)
            .map(String::as_str)
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

fn forget_note(note: Option<&Path>) {
    if let Some(Err(e)) = note.map(std::fs::remove_file) {
        log::warn!("cannot remove the note about a delete: {e}");
    }
}

/// Jobs that left the list; `finish` deletes their files.
#[must_use]
pub struct PendingRemoval {
    removals: Vec<crate::engine::Removal>,
    errors: Vec<CmdError>,
    problems: Vec<CmdError>,
    history_notice: Option<String>,
    note: Option<std::path::PathBuf>,
}

impl PendingRemoval {
    pub fn deletes_files(&self) -> bool {
        self.removals.iter().any(|r| r.deletes_files())
    }

    /// How many torrents have had their files noted (see `Removal::note_files`).
    #[doc(hidden)]
    pub fn noted_for_test(&self) -> usize {
        self.removals.iter().filter(|r| r.files_noted()).count()
    }

    /// Blocks for as long as the drive does: call it with no lock held.
    #[track_caller]
    pub fn finish(self) -> RemovalReport {
        crate::lockcheck::none_held();
        let removed = self.removals.len();
        let errors = self.errors;
        let mut problems = self.problems;
        let mut notices = Vec::new();
        for removal in self.removals {
            match removal.finish() {
                Ok(note) => notices.extend(note),
                Err(e) => problems.push(e.into()),
            }
        }
        for e in &errors {
            log::error!("removal failed: [{}] {}", e.code, e.message);
        }
        for e in &problems {
            log::error!("removed, but: [{}] {}", e.code, e.message);
        }
        for notice in &notices {
            log::warn!("removal: {notice}");
        }
        let went_well = errors.is_empty()
            && problems.is_empty()
            && notices.is_empty()
            && self.history_notice.is_none();
        let mut report = RemovalReport {
            removed,
            errors,
            problems,
            history_notice: self.history_notice,
            notices,
            note: self.note,
        };
        match (&report.note, report.text()) {
            _ if went_well => forget_note(report.note.take().as_deref()),
            (Some(note), Some(text)) => {
                if let Err(e) = std::fs::write(note, text) {
                    log::warn!("cannot note how a delete ended: {e}");
                }
            }
            _ => {}
        }
        report
    }
}

pub fn remove_jobs_with_history<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    store: &Store,
    ids: &[String],
    delete_files: bool,
) -> Result<RemovalReport, CmdError> {
    Ok(remove_jobs_begin(engine, store, ids, delete_files)?.finish())
}

/// `remove_jobs_begin` for the torrents a `removal_choice` was about. One that
/// is another by now stays, with its files, and is reported.
pub fn remove_chosen_begin<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    store: &Store,
    chosen: &[ChosenJob],
    delete_files: bool,
) -> Result<PendingRemoval, CmdError> {
    let (mut ids, mut changed) = (Vec::new(), Vec::new());
    for (id, generation) in chosen {
        match engine.ensure_same(id, *generation) {
            Ok(()) => ids.push(id.clone()),
            Err(e) => changed.push(e.into()),
        }
    }
    let mut pending = remove_jobs_begin(engine, store, &ids, delete_files)?;
    pending.errors.extend(changed);
    Ok(pending)
}

pub fn remove_jobs_begin<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    store: &Store,
    ids: &[String],
    delete_files: bool,
) -> Result<PendingRemoval, CmdError> {
    let history_notice =
        pre_removal_history_notice(&note_locations_before_removal(engine, store, ids)?);
    let mut errors = Vec::new();
    let mut problems = Vec::new();
    let mut removals = Vec::new();
    let mut names: Vec<String> = engine
        .jobs()
        .into_iter()
        .filter(|j| ids.contains(&j.id))
        .map(|j| j.name)
        .collect();
    for id in ids {
        match engine.remove_begin(id, delete_files) {
            Ok(removal) => removals.push(removal),
            Err(e) => errors.push(e.into()),
        }
        // An error can come after the job itself is gone.
        if !engine.has_job(id) {
            problems.extend(forget_job_tags(store, id).err());
        }
    }
    crate::engine::Removal::note_files(&mut removals);
    let mut pending = PendingRemoval {
        removals,
        errors,
        problems,
        history_notice,
        note: None,
    };
    if pending.deletes_files() {
        let more = names.len().saturating_sub(3);
        names.truncate(3);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        let text = format!(
            "The app closed while the files of {}{more} were still being deleted; \
             some may be left on the disk.",
            names.join(", ")
        );
        match store.save_note(&text) {
            Ok(note) => pending.note = Some(note),
            Err(e) => log::warn!("cannot note that a delete runs: {e}"),
        }
    }
    Ok(pending)
}

/// Pick this job's playable video from its own file list, so flat layouts
/// sharing one save root never open a sibling torrent's file.
pub fn video_path_in(content_dir: &str, files: &[crate::engine::FileInfo]) -> Option<PathBuf> {
    let base = Path::new(content_dir);
    if base.is_file() {
        return Some(base.to_path_buf());
    }
    files
        .iter()
        .filter(|f| f.included)
        .chain(files.iter().filter(|f| !f.included))
        .find_map(|f| {
            let path = base.join(&f.name);
            (path.is_file() && is_video_path(&path)).then_some(path)
        })
}

pub fn job_video_path(details: &JobDetails) -> Option<PathBuf> {
    video_path_in(&details.content_dir, &details.files)
}

/// Toggle a tag on a job (creating the tag when needed); returns whether
/// it is assigned afterwards.
pub fn toggle_job_tag(store: &Store, job_id: &str, tag: &str) -> Result<bool, CmdError> {
    let mut tags = store.load_tags()?;
    let (_, assigned) = tags
        .toggle(job_id, tag)
        .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
    store.save_tags(&tags)?;
    Ok(assigned)
}

/// Create a tag if needed and assign it to the job; returns its canonical name.
pub fn create_job_tag(store: &Store, job_id: &str, tag: &str) -> Result<String, CmdError> {
    let mut tags = store.load_tags()?;
    let name = tags
        .assign(job_id, tag)
        .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
    store.save_tags(&tags)?;
    Ok(name)
}

fn bad_tag(e: crate::tags::TagError) -> CmdError {
    CmdError::new("bad_tag", e.to_string())
}

pub fn add_tag_rule(store: &Store, rule: crate::tags::TagRule) -> Result<u64, CmdError> {
    let mut tags = store.load_tags()?;
    let id = tags.add_rule(rule).map_err(bad_tag)?;
    store.save_tags(&tags)?;
    Ok(id)
}

pub fn remove_tag_rule(store: &Store, id: u64) -> Result<(), CmdError> {
    let mut tags = store.load_tags()?;
    if tags.remove_rule(id) {
        store.save_tags(&tags)?;
    }
    Ok(())
}

/// Remember which feed item an automatic download came from, for tag rules.
pub fn record_tag_source(
    store: &Store,
    job_id: &str,
    feed_id: &str,
    title: &str,
) -> Result<(), CmdError> {
    let mut tags = store.load_tags()?;
    tags.record_source(job_id, feed_id, title);
    store.save_tags(&tags)?;
    Ok(())
}

/// Run the tag rules over the torrent list; returns the new tags when changed.
pub fn apply_tag_rules(store: &Store, jobs: &[Job]) -> Result<Option<crate::tags::Tags>, CmdError> {
    let mut tags = store.load_tags()?;
    let subjects = jobs
        .iter()
        .map(|j| (j.id.as_str(), j.name.as_str(), j.size_bytes));
    if !tags.apply_rules(subjects) {
        return Ok(None);
    }
    store.save_tags(&tags)?;
    Ok(Some(tags))
}

/// Give a followed show's new download the tags set on the show.
pub fn copy_show_tags(store: &Store, show: &str, job_id: &str) -> Result<(), CmdError> {
    let mut tags = store.load_tags()?;
    let id = crate::following::show_tag_id(&crate::following::show_key(show));
    let names = tags.tags_for(&id);
    if names.is_empty() {
        return Ok(());
    }
    for name in names {
        tags.assign(job_id, &name)
            .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
    }
    store.save_tags(&tags)?;
    Ok(())
}

/// Jobs carrying `tag`; an empty tag keeps every job.
pub fn jobs_with_tag(jobs: Vec<Job>, tags: &crate::tags::Tags, tag: &str) -> Vec<Job> {
    if tag.is_empty() {
        return jobs;
    }
    jobs.into_iter()
        .filter(|j| tags.is_assigned(&j.id, tag))
        .collect()
}

/// The torrent table's rows: status row, text box, sidebar tag and the saved
/// filter that is switched on, in the chosen order.
pub fn view_jobs(
    jobs: &[Job],
    text_filter: &str,
    tags: &crate::tags::Tags,
    tag_filter: &str,
    prefs: &UiPrefs,
    now: u64,
) -> Vec<Job> {
    let filtered = query_jobs(
        jobs,
        text_filter,
        StatusFilter::from_key(&prefs.status_filter),
        SortField::from_key(&prefs.sort_by),
        prefs.sort_desc,
    );
    let mut filtered = jobs_with_tag(filtered, tags, tag_filter);
    if let Some(saved) = crate::presets::active_filter(prefs) {
        filtered.retain(|j| saved.matches(j, tags, now));
    }
    filtered
}

/// Job ids visible under a clicked status row, current text filter and tag filter.
pub fn visible_job_ids(
    jobs: &[Job],
    text_filter: &str,
    status: StatusFilter,
    tags: &crate::tags::Tags,
    tag_filter: &str,
) -> Vec<String> {
    let filtered = query_jobs(jobs, text_filter, status, SortField::Queue, false);
    jobs_with_tag(filtered, tags, tag_filter)
        .into_iter()
        .map(|j| j.id)
        .collect()
}

/// Drop a removed job's tag assignments; tag names stay available.
pub fn forget_job_tags(store: &Store, job_id: &str) -> Result<(), CmdError> {
    let mut tags = store.load_tags()?;
    if tags.remove_job(job_id) {
        store.save_tags(&tags)?;
    }
    Ok(())
}

pub fn move_job_up<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    engine.move_up(id).map_err(CmdError::from)
}

pub fn move_job_down<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    engine.move_down(id).map_err(CmdError::from)
}

/// Put these torrents first in the queue, or last, among those of their own
/// priority. They keep their order.
pub fn move_jobs_to_end<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    ids: &[String],
    top: bool,
) -> Result<(), CmdError> {
    engine.move_to_end(ids, top).map_err(CmdError::from)
}

/// The torrent's metadata as a `.torrent` file, and a name to save it under.
pub fn torrent_file<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<(String, Vec<u8>), CmdError> {
    let jobs = engine.jobs();
    let Some(job) = jobs.iter().find(|j| j.id == id) else {
        return Err(EngineError::UnknownId(id.to_owned()).into());
    };
    let bytes = engine.torrent_of(id).ok_or_else(|| {
        CmdError::new(
            "not_ready",
            "This torrent's details have not arrived from its peers yet",
        )
    })?;
    let name = crate::engine::data_folder_name(&job.name, id);
    Ok((format!("{name}.torrent"), bytes))
}

/// "12.4 GB, 3.1 GB left": the size of the selected torrents together, for
/// the bar above the list. Empty while no size is known.
pub fn selection_size<'a>(chosen: impl Iterator<Item = &'a Job>) -> String {
    let (mut size, mut here) = (0u64, 0u64);
    for job in chosen {
        size += job.size_bytes;
        here += job.downloaded_bytes.min(job.size_bytes);
    }
    if size == 0 {
        return String::new();
    }
    let left = size - here;
    let total = format_size(size);
    match left {
        0 => total,
        left => format!("{total}, {} left", format_size(left)),
    }
}

pub fn set_jobs_priority<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    ids: &[String],
    priority: crate::engine::Priority,
) -> Result<(), CmdError> {
    for id in ids {
        engine.set_priority(id, priority).map_err(CmdError::from)?;
    }
    Ok(())
}

pub fn set_file_enabled<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    index: usize,
    enabled: bool,
) -> Result<(), CmdError> {
    engine
        .set_file_enabled(id, index, enabled)
        .map_err(CmdError::from)
}

pub fn list_files<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<Vec<crate::peersession::ListedFile>, CmdError> {
    Ok(engine
        .file_list(id)
        .map_err(CmdError::from)?
        .unwrap_or_default())
}

pub fn set_only_files<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    only: Vec<usize>,
) -> Result<(), CmdError> {
    engine
        .set_only_files(id, only.into_iter().collect())
        .map_err(CmdError::from)
}

pub fn set_file_priorities<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    order: Vec<usize>,
) -> Result<(), CmdError> {
    engine
        .set_file_priorities(id, order)
        .map_err(CmdError::from)
}

pub fn resolve_magnet_files<B: crate::engine::Backend>(
    engine: &Engine<B>,
    link: &str,
) -> Result<Vec<crate::peersession::ListedFile>, CmdError> {
    engine.resolve_files(link).map_err(CmdError::from)
}

/// Parsed-title filters for a feed rule. Empty strings mean "any".
#[derive(Debug, Clone, Default)]
pub struct SmartRule {
    pub min_quality: String,
    pub source: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub version: String,
    pub group: String,
}

/// Whether an address can be subscribed to.
pub(crate) fn feed_url_ok(url: &str) -> bool {
    validate_feed_url(url).is_ok()
}

fn validate_feed_url(url: &str) -> Result<(), CmdError> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    let host_ok = rest.is_some_and(|r| !r.split(['/', '?', '#']).next().unwrap_or("").is_empty());
    if !host_ok {
        return Err(bad_url("feed url must be an http(s) url with a host"));
    }
    Ok(())
}

pub fn add_feed(
    store: &Store,
    url: &str,
    filter: &str,
    episodes: &str,
    must: &str,
    must_not: &str,
    rule_dir: &str,
) -> Result<String, CmdError> {
    add_feed_with_rule(
        store,
        url,
        filter,
        episodes,
        must,
        must_not,
        rule_dir,
        &SmartRule::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn add_feed_with_rule(
    store: &Store,
    url: &str,
    filter: &str,
    episodes: &str,
    must: &str,
    must_not: &str,
    rule_dir: &str,
    rule: &SmartRule,
) -> Result<String, CmdError> {
    validate_feed_url(url)?;
    let mut feed = Feed::new(url, filter);
    feed.episodes = episodes.to_owned();
    feed.must = must.to_owned();
    feed.must_not = must_not.to_owned();
    feed.rule_dir = rule_dir.to_owned();
    apply_smart_rule(&mut feed, rule);
    // New filter fields are validated by use, not by add: a bad episode
    // spec fails closed at poll time with a visible feed error.
    let id = feed.id.clone();
    store.add_feed(&feed).map_err(CmdError::from)?;
    Ok(id)
}

fn apply_smart_rule(feed: &mut Feed, rule: &SmartRule) {
    feed.min_quality = rule.min_quality.trim().to_owned();
    feed.source = rule.source.trim().to_owned();
    feed.video_codec = rule.video_codec.trim().to_owned();
    feed.audio_codec = rule.audio_codec.trim().to_owned();
    feed.version = rule.version.trim().to_owned();
    feed.group = rule.group.trim().to_owned();
}

#[allow(clippy::too_many_arguments)]
pub fn update_feed(
    store: &Store,
    id: &str,
    filter: &str,
    episodes: &str,
    must: &str,
    must_not: &str,
    rule_dir: &str,
    rule: &SmartRule,
) -> Result<(), CmdError> {
    let feeds = store.load_feeds().map_err(CmdError::from)?;
    let Some(mut feed) = feeds.into_iter().find(|f| f.id == id) else {
        return Err(CmdError::new("not_found", "feed not found"));
    };
    feed.filter = filter.to_owned();
    feed.episodes = episodes.to_owned();
    feed.must = must.to_owned();
    feed.must_not = must_not.to_owned();
    feed.rule_dir = rule_dir.to_owned();
    apply_smart_rule(&mut feed, rule);
    store.add_feed(&feed).map_err(CmdError::from)
}

pub fn remove_feed(store: &Store, id: &str) -> Result<bool, CmdError> {
    store.remove_feed(id).map_err(CmdError::from)
}

/// Add a feed subscription: URL plus an optional display name. Matching
/// lives in download rules now, so no filter fields here.
pub fn add_feed_subscription(store: &Store, url: &str, name: &str) -> Result<String, CmdError> {
    validate_feed_url(url)?;
    let mut feed = Feed::new(url, "");
    feed.name = name.trim().to_owned();
    let id = feed.id.clone();
    store.add_feed(&feed).map_err(CmdError::from)?;
    Ok(id)
}

/// Point an existing feed at a new URL. The feed id, rules, read marks and
/// seen history stay as they are; only `url` changes. Another feed already
/// using the same URL is rejected.
pub fn set_feed_url(store: &Store, id: &str, url: &str) -> Result<(), CmdError> {
    let url = url.trim();
    validate_feed_url(url)?;
    let mut feeds = store.load_feeds().map_err(CmdError::from)?;
    if feeds.iter().any(|f| f.id != id && f.url == url) {
        return Err(bad_url("another feed already uses this url"));
    }
    let Some(feed) = feeds.iter_mut().find(|f| f.id == id) else {
        return Err(CmdError::new("not_found", "feed not found"));
    };
    if feed.url == url {
        return Ok(());
    }
    let old = std::mem::replace(&mut feed.url, url.to_owned());
    store.save_feeds(&feeds).map_err(CmdError::from)?;
    // Shows limited to this feed keep following it under its new address.
    for mut series in store.load_series().map_err(CmdError::from)? {
        let mut changed = false;
        for u in series.feed_urls.iter_mut().filter(|u| **u == old) {
            url.clone_into(u);
            changed = true;
        }
        if changed {
            series.feed_urls.dedup();
            store.upsert_series(&series).map_err(CmdError::from)?;
        }
    }
    Ok(())
}

/// Rename a feed subscription. The id stays fixed; change the URL with
/// [`set_feed_url`].
pub fn rename_feed(store: &Store, id: &str, name: &str) -> Result<(), CmdError> {
    let feeds = store.load_feeds().map_err(CmdError::from)?;
    let Some(mut feed) = feeds.into_iter().find(|f| f.id == id) else {
        return Err(CmdError::new("not_found", "feed not found"));
    };
    feed.name = name.trim().to_owned();
    store.add_feed(&feed).map_err(CmdError::from)
}

/// Quality and folder used for shows followed from a feed.
pub fn set_feed_follow_options(
    store: &Store,
    id: &str,
    quality: &str,
    folder: &str,
    own_folders: bool,
) -> Result<(), CmdError> {
    let Some(mut feed) = store.load_feeds()?.into_iter().find(|f| f.id == id) else {
        return Err(CmdError::new("not_found", "feed not found"));
    };
    feed.follow_quality = quality.trim().to_owned();
    feed.rule_dir = folder.trim().to_owned();
    feed.show_folders = own_folders;
    store.add_feed(&feed).map_err(CmdError::from)
}

/// Search tab: like [`search_entries_filtered`], optionally narrowed to
/// shows carrying `tag`. A tag alone lists everything from those shows.
pub fn search_hits(
    store: &Store,
    query: &str,
    facets: &FacetFilter,
    tag: &str,
) -> Result<Vec<CachedEntry>, CmdError> {
    if tag.is_empty() {
        return search_entries_filtered(store, query, facets);
    }
    let tags = store.load_tags()?;
    let picks = store.load_picks()?;
    let mut hits = Vec::new();
    for (_, entries) in store.load_all_entry_caches()? {
        hits.extend(entries.into_iter().filter(|e| {
            crate::rules::all_words_hit(&e.title, query)
                && crate::rules::facet_matches(&e.title, facets)
                && crate::following::show_of(&e.title, &picks).is_some_and(|(show, _)| {
                    let id = crate::following::show_tag_id(&crate::following::show_key(&show));
                    tags.is_assigned(&id, tag)
                })
        }));
    }
    hits.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
    Ok(hits)
}

/// Cached entries for one feed, newest first, optionally filtered by a
/// case-insensitive multi-word query (all words must match, any order) and
/// parsed-release facets.
pub fn feed_entries(
    store: &Store,
    feed_id: &str,
    query: &str,
) -> Result<Vec<CachedEntry>, CmdError> {
    feed_entries_filtered(store, feed_id, query, &FacetFilter::default())
}

pub fn feed_entries_filtered(
    store: &Store,
    feed_id: &str,
    query: &str,
    facets: &FacetFilter,
) -> Result<Vec<CachedEntry>, CmdError> {
    let mut list = store.load_entry_cache(feed_id).map_err(CmdError::from)?;
    list.retain(|e| {
        crate::rules::all_words_hit(&e.title, query)
            && crate::rules::facet_matches(&e.title, facets)
    });
    list.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
    Ok(list)
}

pub fn search_entries(store: &Store, query: &str) -> Result<Vec<CachedEntry>, CmdError> {
    search_entries_filtered(store, query, &FacetFilter::default())
}

/// Multi-word search across all cached feeds: every word must appear in the
/// title (case-insensitive, any order), plus optional facet narrowing.
pub fn search_entries_filtered(
    store: &Store,
    query: &str,
    facets: &FacetFilter,
) -> Result<Vec<CachedEntry>, CmdError> {
    if query.trim().is_empty() && facets.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for (_, entries) in store.load_all_entry_caches().map_err(CmdError::from)? {
        for e in entries {
            if crate::rules::all_words_hit(&e.title, query)
                && crate::rules::facet_matches(&e.title, facets)
            {
                hits.push(e);
            }
        }
    }
    hits.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
    Ok(hits)
}

// Download rules (the RSS Downloader): persisted in rules.json,
// independent of feeds, each with its own feed checklist.

fn bad_rule(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_rule", msg)
}

/// Raw text fields for a download rule form.
#[derive(Debug, Clone, Default)]
pub struct RuleInput {
    pub name: String,
    pub show: String,
    pub episodes: String,
    pub must: String,
    pub must_not: String,
    pub rule_dir: String,
    pub min_quality: String,
    pub resolution: String,
    pub source: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub version: String,
    pub group: String,
    pub use_regex: bool,
    pub ignore_days: String,
    pub layout: String,
    pub enabled: bool,
    pub feed_ids: Vec<String>,
    pub require_approval: bool,
}

fn apply_rule_input(
    rule: &mut DownloadRule,
    input: &RuleInput,
    store: &Store,
) -> Result<(), CmdError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(bad_rule("name must be non-empty"));
    }
    // Feed checklist must reference known feeds, so a removed feed cannot
    // linger in a rule and silently narrow it.
    if !input.feed_ids.is_empty() {
        let feeds = store.load_feeds().map_err(CmdError::from)?;
        for id in &input.feed_ids {
            if !feeds.iter().any(|f| &f.id == id) {
                return Err(bad_rule("rule applies to an unknown feed"));
            }
        }
    }
    let ignore_days = input.ignore_days.trim();
    let ignore_days = if ignore_days.is_empty() {
        0
    } else {
        ignore_days
            .parse::<u64>()
            .map_err(|_| bad_rule("ignore-days must be a number"))?
    };
    // Fail closed: a typo must surface, not silently match nothing (or,
    // for an unknown quality label, silently match everything).
    if !input.episodes.trim().is_empty() {
        crate::rss::parse_episode_spec(&input.episodes)
            .map_err(|e| bad_rule(format!("bad episode spec: {e}")))?;
    }
    if !input.min_quality.trim().is_empty()
        && crate::release::Quality::from_label(&input.min_quality).is_none()
    {
        return Err(bad_rule(format!(
            "unknown quality: {}",
            input.min_quality.trim()
        )));
    }
    // Feed scope: empty means All feeds. Callers canonicalize an all-checked
    // list to empty; a partial list is kept explicit.
    let feeds = if input.feed_ids.is_empty() {
        Vec::new()
    } else {
        store.load_feeds().map_err(CmdError::from)?
    };
    let mut feed_ids = input.feed_ids.clone();
    feed_ids.sort();
    feed_ids.dedup();
    let all_checked = !feeds.is_empty()
        && feed_ids.len() == feeds.len()
        && feeds.iter().all(|f| feed_ids.iter().any(|id| id == &f.id));
    if all_checked {
        feed_ids.clear();
    }
    let mut next = rule.clone();
    next.name = name.to_owned();
    next.enabled = input.enabled;
    next.show = input.show.trim().to_owned();
    next.episodes = input.episodes.trim().to_owned();
    next.must = input.must.trim().to_owned();
    next.must_not = input.must_not.trim().to_owned();
    next.rule_dir = input.rule_dir.trim().to_owned();
    next.min_quality = input.min_quality.trim().to_owned();
    next.resolution = input.resolution.trim().to_owned();
    next.source = input.source.trim().to_owned();
    next.video_codec = input.video_codec.trim().to_owned();
    next.audio_codec = input.audio_codec.trim().to_owned();
    next.version = input.version.trim().to_owned();
    next.group = input.group.trim().to_owned();
    next.use_regex = input.use_regex;
    next.ignore_days = ignore_days;
    next.layout = crate::rules::RuleLayout::from_key(&input.layout);
    next.feed_ids = feed_ids;
    next.require_approval = input.require_approval;
    if next.is_empty_filter() {
        return Err(bad_rule(
            "add a show, episode, or at least one filter field",
        ));
    }
    *rule = next;
    Ok(())
}

/// Feed checklist for a rule: zero checked is rejected; every feed checked
/// canonicalizes to empty ("All feeds"), a subset stays explicit.
pub fn rule_feed_scope(
    all_feeds: &[String],
    checked_feeds: &[String],
) -> Result<Vec<String>, CmdError> {
    if checked_feeds.is_empty() {
        return Err(bad_rule("select at least one feed, or use All feeds"));
    }
    if !all_feeds.is_empty()
        && all_feeds
            .iter()
            .all(|id| checked_feeds.iter().any(|c| c == id))
    {
        return Ok(Vec::new());
    }
    Ok(checked_feeds.to_vec())
}

/// Tick boxes that are checked for a loaded rule's simple filter fields.
pub fn rule_facet_ticks(rule: &DownloadRule) -> Vec<(String, String)> {
    let split = |field: &str| -> Vec<String> {
        field
            .split(',')
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let mut out = Vec::new();
    for (category, field) in [
        ("Resolution", &rule.resolution),
        ("Video", &rule.video_codec),
        ("Audio", &rule.audio_codec),
        ("Source", &rule.source),
        ("Group", &rule.group),
    ] {
        for value in split(field) {
            out.push((category.to_owned(), value));
        }
    }
    out
}

pub fn list_rules(store: &Store) -> Result<Vec<DownloadRule>, CmdError> {
    let mut rules = store.load_rules().map_err(CmdError::from)?;
    rules.sort_by_key(|a| a.name.to_lowercase());
    Ok(rules)
}

pub fn add_rule(store: &Store, input: &RuleInput) -> Result<String, CmdError> {
    let mut rule = DownloadRule::new(&input.name);
    apply_rule_input(&mut rule, input, store)?;
    if store
        .load_rules()
        .map_err(CmdError::from)?
        .iter()
        .any(|r| r.id == rule.id)
    {
        return Err(CmdError::new("duplicate", "rule already exists"));
    }
    let id = rule.id.clone();
    store.upsert_rule(&rule).map_err(CmdError::from)?;
    Ok(id)
}

pub fn update_rule(store: &Store, id: &str, input: &RuleInput) -> Result<(), CmdError> {
    let mut rules = store.load_rules().map_err(CmdError::from)?;
    let Some(rule) = rules.iter_mut().find(|r| r.id == id) else {
        return Err(CmdError::new("not_found", "rule not found"));
    };
    apply_rule_input(rule, input, store)?;
    store.upsert_rule(rule).map_err(CmdError::from)
}

pub fn remove_rule(store: &Store, id: &str) -> Result<bool, CmdError> {
    store.remove_rule(id).map_err(CmdError::from)
}

pub fn toggle_rule(store: &Store, id: &str, enabled: bool) -> Result<(), CmdError> {
    let mut rules = store.load_rules().map_err(CmdError::from)?;
    let Some(rule) = rules.iter_mut().find(|r| r.id == id) else {
        return Err(CmdError::new("not_found", "rule not found"));
    };
    rule.enabled = enabled;
    store.upsert_rule(rule).map_err(CmdError::from)
}

/// Copy a rule under "<name> copy", keeping its feeds and filters.
pub fn duplicate_rule(store: &Store, id: &str) -> Result<String, CmdError> {
    let rules = store.load_rules().map_err(CmdError::from)?;
    let Some(rule) = rules.iter().find(|r| r.id == id) else {
        return Err(CmdError::new("not_found", "rule not found"));
    };
    let mut copy = rule.clone();
    copy.name = format!("{} copy", rule.name);
    copy.id = DownloadRule::new(&copy.name).id;
    if rules.iter().any(|r| r.id == copy.id) {
        copy.id = format!("{}-{}", copy.id, rule.id);
    }
    let id = copy.id.clone();
    store.upsert_rule(&copy).map_err(CmdError::from)?;
    Ok(id)
}

/// Move per-feed rule fields into standalone rules (one per feed that had
/// any rule field set). Runs once: a settings marker skips later calls, and
/// the feeds' legacy fields are cleared in the same pass so disabled or
/// deleted rules can never match via the legacy fallback again, nor be
/// resurrected by a re-run. Returns the number of rules created.
pub fn migrate_feed_rules(store: &Store) -> Result<usize, CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    if settings.rules_migrated {
        return Ok(0);
    }
    let feeds = store.load_feeds().map_err(CmdError::from)?;
    let existing = store.load_rules().map_err(CmdError::from)?;
    let have: std::collections::HashSet<String> = existing.iter().map(|r| r.id.clone()).collect();
    let mut added = 0;
    for rule in crate::rules::migrate_feeds_to_rules(&feeds) {
        if have.contains(&rule.id) {
            continue;
        }
        store.upsert_rule(&rule).map_err(CmdError::from)?;
        added += 1;
    }
    for mut feed in feeds {
        let legacy = !feed.filter.trim().is_empty()
            || !feed.episodes.trim().is_empty()
            || !feed.must.trim().is_empty()
            || !feed.must_not.trim().is_empty()
            || !feed.rule_dir.trim().is_empty()
            || !feed.min_quality.trim().is_empty()
            || !feed.source.trim().is_empty()
            || !feed.video_codec.trim().is_empty()
            || !feed.audio_codec.trim().is_empty()
            || !feed.version.trim().is_empty()
            || !feed.group.trim().is_empty();
        if !legacy {
            continue;
        }
        feed.filter.clear();
        feed.episodes.clear();
        feed.must.clear();
        feed.must_not.clear();
        feed.rule_dir.clear();
        feed.min_quality.clear();
        feed.source.clear();
        feed.video_codec.clear();
        feed.audio_codec.clear();
        feed.version.clear();
        feed.group.clear();
        store.add_feed(&feed).map_err(CmdError::from)?;
    }
    settings.rules_migrated = true;
    store.save_settings(&settings).map_err(CmdError::from)?;
    Ok(added)
}

/// Save dir for an auto-download: the matched rule's dir, else the
/// settings default. The feed's own `rule_dir` is legacy (cleared by the
/// rule migration) and is not consulted.
pub fn rule_save_dir(settings: &Settings, rule: Option<&DownloadRule>) -> String {
    let override_dir = rule
        .map(|r| r.rule_dir.as_str())
        .filter(|d| !d.trim().is_empty());
    resolve_save_dir(settings, override_dir)
}

/// Layout one rule's downloads land in: its override, or the global
/// default when the rule says `Default`.
pub fn rule_layout_for(store: &Store, rule: &DownloadRule) -> ContentLayout {
    rule.layout.resolve(default_layout(store))
}

/// First enabled rule applying to this feed whose filters match the title.
/// The poll worker and manual downloads use it for the dir/layout override.
pub fn matching_rule<'a>(
    rules: &'a [DownloadRule],
    feed_id: &str,
    title: &str,
) -> Option<&'a DownloadRule> {
    rules
        .iter()
        .find(|r| r.enabled && r.applies_to(feed_id) && crate::rules::title_matches_rule(r, title))
}

/// Titles from the selected feeds' caches that match `rule`, newest first,
/// capped for preview rendering.
pub fn rule_preview(
    store: &Store,
    rule: &DownloadRule,
    limit: usize,
) -> Result<Vec<CachedEntry>, CmdError> {
    let mut out = Vec::new();
    let caches = store.load_all_entry_caches().map_err(CmdError::from)?;
    for (feed_id, entries) in &caches {
        if !rule.applies_to(feed_id) {
            continue;
        }
        for e in entries {
            if crate::rules::title_matches_rule(rule, &e.title) {
                out.push(e.clone());
            }
        }
    }
    out.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
    out.truncate(limit);
    Ok(out)
}

/// Distinct parsed values across the selected feeds' caches, for the
/// simple-mode tick boxes. Empty `feed_ids` means all feeds.
pub fn facet_options_for_feeds(
    store: &Store,
    feed_ids: &[String],
) -> Result<FacetOptions, CmdError> {
    let mut titles: Vec<String> = Vec::new();
    for (feed_id, entries) in store.load_all_entry_caches().map_err(CmdError::from)? {
        if !feed_ids.is_empty() && !feed_ids.iter().any(|id| id == &feed_id) {
            continue;
        }
        for e in &entries {
            titles.push(e.title.clone());
        }
    }
    let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
    Ok(crate::rules::facets_from_titles(&refs))
}

/// Apply simple-mode tick boxes to a rule.
pub fn apply_simple_facets(rule: &mut DownloadRule, facets: &SimpleFacets) {
    crate::rules::simple_to_rule(rule, facets);
}

pub fn get_settings(store: &Store) -> Result<Settings, CmdError> {
    store.load_settings().map_err(CmdError::from)
}

pub fn save_settings(store: &Store, settings: &Settings) -> Result<(), CmdError> {
    if !(1..=1000).contains(&settings.per_torrent_cap) {
        return Err(bad_settings("per_torrent_cap", "must be 1-1000"));
    }
    if !(1..=1000).contains(&settings.total_cap) {
        return Err(bad_settings("total_cap", "must be 1-1000"));
    }
    if settings.total_cap < settings.per_torrent_cap {
        return Err(bad_settings(
            "total_cap",
            "must be at least the per-torrent limit",
        ));
    }
    if !(1..=50).contains(&settings.max_active) {
        return Err(bad_settings("max_active", "must be 1-50"));
    }
    if settings.save_path.trim().is_empty() {
        return Err(bad_settings("save_path", "must be non-empty"));
    }
    let saved = store.load_settings();
    if saved.map_or(true, |s| s.save_path != settings.save_path) {
        crate::library_folders::refuse(store, &[settings.save_path.trim().into()], &[])
            .map_err(|e| bad_settings("save_path", &e))?;
    }
    if !(60..=86400).contains(&settings.poll_secs) {
        return Err(bad_settings("poll_secs", "must be 60-86400"));
    }
    if settings.down_cap_kbps > 1_000_000 {
        return Err(bad_settings("down_cap_kbps", "must be 0-1000000"));
    }
    if settings.up_cap_kbps > 1_000_000 {
        return Err(bad_settings("up_cap_kbps", "must be 0-1000000"));
    }
    if settings.alt_down_cap_kbps > 1_000_000 {
        return Err(bad_settings("alt_down_cap_kbps", "must be 0-1000000"));
    }
    if settings.alt_up_cap_kbps > 1_000_000 {
        return Err(bad_settings("alt_up_cap_kbps", "must be 0-1000000"));
    }
    if !(0.0..=100.0).contains(&settings.share_ratio) {
        return Err(bad_settings("share_ratio", "must be 0-100"));
    }
    if settings.seed_time_mins > 525_600 {
        return Err(bad_settings("seed_time_mins", "must be 0-525600"));
    }
    if settings.tracker_interval_secs != 0
        && !(60..=86400).contains(&settings.tracker_interval_secs)
    {
        return Err(bad_settings(
            "tracker_interval_secs",
            "must be 0 or 60-86400",
        ));
    }
    let tracker_url = settings.tracker_list_url.trim();
    if !http_url_ok(tracker_url) {
        return Err(bad_settings(
            "tracker_list_url",
            "must be an http(s) url with a host",
        ));
    }
    crate::net::proxy_plan(&settings.proxy_url, settings.proxy_all)
        .map_err(|e| bad_settings("proxy_url", &e))?;
    crate::vpn::validate_adapter_name(&settings.vpn_adapter)
        .map_err(|e| bad_settings("vpn_adapter", &e))?;
    if settings.blocklist_enabled {
        let path = settings.blocklist_path.trim();
        let url = settings.blocklist_url.trim();
        if path.is_empty() && url.is_empty() {
            return Err(bad_settings(
                "blocklist",
                "set a blocklist file or URL, or turn blocklists off",
            ));
        }
        if !url.is_empty() {
            if !http_url_ok(url) {
                return Err(bad_settings(
                    "blocklist_url",
                    "must be an http(s) url with a host",
                ));
            }
        } else if path.starts_with("http://") || path.starts_with("https://") {
            if !http_url_ok(path) {
                return Err(bad_settings(
                    "blocklist_path",
                    "must be an http(s) url with a host",
                ));
            }
        } else {
            let meta = std::fs::metadata(path)
                .map_err(|_| bad_settings("blocklist_path", "file not found"))?;
            if !meta.is_file() {
                return Err(bad_settings("blocklist_path", "not a file"));
            }
        }
    }
    if settings.geoip_enabled {
        let path = settings.geoip_db_path.trim();
        // Empty means the built-in database.
        if !path.is_empty() {
            let meta = std::fs::metadata(path)
                .map_err(|_| bad_settings("geoip_db_path", "file not found"))?;
            if !meta.is_file() {
                return Err(bad_settings("geoip_db_path", "not a file"));
            }
        }
    }
    store.save_settings(settings).map_err(CmdError::from)
}

/// Raw text fields for a series form. Group lists are comma-separated.
#[derive(Debug, Clone, Default)]
pub struct SeriesInput {
    pub title: String,
    pub aliases: String,
    pub feed_urls: String,
    pub folder: String,
    pub monitored: bool,
    pub min_quality: String,
    pub source: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub version: String,
    pub required_group: String,
    pub preferred_groups: String,
    pub avoided_groups: String,
    pub wait_hours: String,
    pub batch: String,
}

fn split_list(s: &str) -> Vec<String> {
    s.split([',', '\n'])
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn bad_series(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_series", msg)
}

fn apply_series_input(series: &mut Series, input: &SeriesInput) -> Result<(), CmdError> {
    let title = input.title.trim();
    if title.is_empty() {
        return Err(bad_series("title must be non-empty"));
    }
    series.title = title.to_owned();
    series.aliases = split_list(&input.aliases);
    let mut urls = Vec::new();
    for raw in split_list(&input.feed_urls) {
        validate_feed_url(&raw)?;
        urls.push(raw);
    }
    series.feed_urls = urls;
    series.folder = input.folder.trim().to_owned();
    series.monitored = input.monitored;
    let wait_trimmed = input.wait_hours.trim();
    let wait_hours: u64 = if wait_trimmed.is_empty() {
        0
    } else {
        wait_trimmed
            .parse()
            .map_err(|_| bad_series("wait_hours must be a number"))?
    };
    let batch_label = input.batch.trim();
    let batch = if batch_label.is_empty() {
        BatchPolicy::default()
    } else {
        BatchPolicy::from_label(batch_label).ok_or_else(|| bad_series("unknown batch policy"))?
    };
    let before = series.profile.clone();
    series.profile = QualityProfile {
        min_quality: input.min_quality.trim().to_owned(),
        source: input.source.trim().to_owned(),
        video_codec: input.video_codec.trim().to_owned(),
        audio_codec: input.audio_codec.trim().to_owned(),
        version: input.version.trim().to_owned(),
        required_group: input.required_group.trim().to_owned(),
        preferred_groups: split_list(&input.preferred_groups),
        avoided_groups: split_list(&input.avoided_groups),
        wait_hours,
        batch,
        max_resolution: series.profile.max_resolution.clone(),
        preferred_codec: series.profile.preferred_codec.clone(),
        preferred_channels: series.profile.preferred_channels.clone(),
        ranked_groups: series.profile.ranked_groups,
    };
    // A direct quality edit unlinks the preset; other edits keep it.
    if series.profile != before {
        series.preset_id = None;
    }
    Ok(())
}

pub fn list_series(store: &Store) -> Result<Vec<Series>, CmdError> {
    store.load_series().map_err(CmdError::from)
}

pub fn add_series(store: &Store, input: &SeriesInput) -> Result<String, CmdError> {
    let title = input.title.trim();
    if title.is_empty() {
        return Err(bad_series("title must be non-empty"));
    }
    let id = series_id_for(title);
    if store
        .load_series()
        .map_err(CmdError::from)?
        .iter()
        .any(|s| s.id == id)
    {
        return Err(CmdError::new("duplicate", "series already exists"));
    }
    let mut series = Series::new(&id, title);
    apply_series_input(&mut series, input)?;
    store.upsert_series(&series).map_err(CmdError::from)?;
    Ok(id)
}

pub fn update_series(store: &Store, id: &str, input: &SeriesInput) -> Result<(), CmdError> {
    if id.trim().is_empty() {
        return Err(bad_series("id must be non-empty"));
    }
    let mut list = store.load_series().map_err(CmdError::from)?;
    let Some(series) = list.iter_mut().find(|s| s.id == id) else {
        return Err(CmdError::new("not_found", "series not found"));
    };
    apply_series_input(series, input)?;
    store.upsert_series(series).map_err(CmdError::from)
}

pub fn remove_series(store: &Store, id: &str) -> Result<bool, CmdError> {
    store.remove_series(id).map_err(CmdError::from)
}

/// Quality presets (PT-07): thin command wrappers over `quality_presets`.
pub fn list_quality_presets(store: &Store) -> Result<Vec<QualityPreset>, CmdError> {
    store.load_quality_presets().map_err(CmdError::from)
}

pub fn create_quality_preset(
    store: &Store,
    name: &str,
    profile: &QualityProfile,
) -> Result<QualityPreset, CmdError> {
    crate::quality_presets::create_preset(store, name, profile).map_err(CmdError::from)
}

pub fn update_quality_preset(
    store: &Store,
    id: &str,
    name: &str,
    profile: &QualityProfile,
) -> Result<QualityPreset, CmdError> {
    crate::quality_presets::update_preset(store, id, name, profile).map_err(CmdError::from)
}

pub fn rename_quality_preset(
    store: &Store,
    id: &str,
    name: &str,
) -> Result<QualityPreset, CmdError> {
    crate::quality_presets::rename_preset(store, id, name).map_err(CmdError::from)
}

pub fn delete_quality_preset(store: &Store, id: &str) -> Result<Vec<String>, CmdError> {
    crate::quality_presets::delete_preset(store, id).map_err(CmdError::from)
}

pub fn assign_quality_preset(
    store: &Store,
    id: &str,
    series_ids: &[String],
) -> Result<Vec<String>, CmdError> {
    crate::quality_presets::assign_preset(store, id, series_ids).map_err(CmdError::from)
}

pub fn unlink_quality_preset(store: &Store, series_id: &str) -> Result<bool, CmdError> {
    crate::quality_presets::unlink_series(store, series_id).map_err(CmdError::from)
}

/// Apply tick-list changes (link/unlink per show) in one transaction.
pub fn apply_quality_preset_shows(
    store: &Store,
    id: &str,
    desired: &[(String, bool)],
) -> Result<Vec<String>, CmdError> {
    crate::quality_presets::apply_preset_shows(store, id, desired).map_err(CmdError::from)
}

/// Repair a damaged preset file (see `quality_presets::repair_presets`):
/// one explicit action, shows unlinked before the preset file is written.
pub fn repair_quality_presets(
    store: &Store,
) -> Result<crate::quality_presets::RepairOutcome, CmdError> {
    crate::quality_presets::repair_presets(store).map_err(CmdError::from)
}

/// Shows a repair would unlink; saves nothing.
pub fn repair_preset_preview(store: &Store) -> Result<Vec<String>, CmdError> {
    crate::quality_presets::repair_preview(store).map_err(CmdError::from)
}

/// Preview a repair as a pending change; saves nothing.
pub fn preview_repair(store: &Store) -> Result<PendingRepair, CmdError> {
    crate::quality_presets::preview_repair(store).map_err(CmdError::from)
}

/// Apply exactly a previewed pending repair, or report the changed state
/// instead of applying (see `RepairConfirmResult`).
pub fn confirm_repair(
    store: &Store,
    pending: &PendingRepair,
) -> Result<RepairConfirmResult, CmdError> {
    crate::quality_presets::confirm_repair(store, pending).map_err(CmdError::from)
}

/// Preview a preset edit/delete as a pending change (see
/// `quality_presets::PendingPresetChange`); saves nothing.
pub fn preview_quality_preset_change(
    store: &Store,
    id: &str,
    name: &str,
    profile: &QualityProfile,
) -> Result<PendingPresetChange, CmdError> {
    crate::quality_presets::preview_preset_change(store, id, name, profile).map_err(CmdError::from)
}

pub fn preview_quality_preset_delete(
    store: &Store,
    id: &str,
) -> Result<PendingPresetChange, CmdError> {
    crate::quality_presets::preview_preset_delete(store, id).map_err(CmdError::from)
}

/// Apply exactly a previewed pending change, or report the changed
/// affected set instead of applying (see `ConfirmResult`).
pub fn confirm_quality_preset_change(
    store: &Store,
    pending: &PendingPresetChange,
) -> Result<ConfirmResult, CmdError> {
    crate::quality_presets::confirm_preset_change(store, pending).map_err(CmdError::from)
}

/// Titles a confirmed preset edit/delete would affect; saves nothing.
pub fn quality_preset_linked_titles(
    store: &Store,
    id: &str,
    profile: &QualityProfile,
) -> Result<Vec<String>, CmdError> {
    crate::quality_presets::preview_edit(store, id, profile).map_err(CmdError::from)
}

/// Insert one series per migrated feed, skipping ids already present.
/// Returns the number of series created.
pub fn migrate_feeds_to_series_cmd(store: &Store) -> Result<usize, CmdError> {
    let feeds = store.load_feeds().map_err(CmdError::from)?;
    let mut existing = store.load_series().map_err(CmdError::from)?;
    let have: std::collections::HashSet<String> = existing.iter().map(|s| s.id.clone()).collect();
    let mut added = 0;
    for series in crate::store::migrate_feeds_to_series(&feeds) {
        if have.contains(&series.id) {
            continue;
        }
        existing.push(series);
        added += 1;
    }
    if added > 0 {
        store.save_series(&existing).map_err(CmdError::from)?;
    }
    Ok(added)
}

// qBittorrent BT_backup import (planner output executed against the engine;
// plain structs only, so later UI wiring needs no Slint types).

fn bad_qbimport(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_qbimport", msg)
}

/// Resolve the backup dir: a qBittorrent data dir containing `BT_backup`
/// works, as does the `BT_backup` dir itself.
pub fn resolve_qb_backup_dir(dir: &str) -> PathBuf {
    let base = PathBuf::from(dir);
    let nested = base.join("BT_backup");
    if nested.is_dir() {
        nested
    } else {
        base
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QbIssueRow {
    pub text: String,
    pub warning: bool,
}

/// One preview row per `.torrent` in the backup dir. `error` is `Some` for a
/// corrupt torrent (nothing else in the row is usable); per-row planner
/// issues never fail the whole preview.
#[derive(Debug, Clone, Default, Serialize)]
pub struct QbPreviewRow {
    pub info_hash: String,
    pub name: String,
    pub torrent_path: String,
    pub save_path: String,
    pub content_root: String,
    pub engine_layout_ok: bool,
    pub already_added: bool,
    pub paused: bool,
    pub category: Option<String>,
    pub tags: Option<String>,
    pub total_files: usize,
    pub present_files: usize,
    pub missing_files: usize,
    pub short_files: usize,
    pub issues: Vec<QbIssueRow>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QbImportSummary {
    pub added: usize,
    pub skipped: usize,
    pub failed: usize,
    pub problems: Vec<String>,
}

/// Where qBittorrent keeps its data on Windows, if it has any there.
pub fn default_qb_dir(local_app_data: Option<&str>) -> Option<String> {
    let dir = Path::new(local_app_data?).join("qBittorrent");
    dir.join("BT_backup")
        .is_dir()
        .then(|| dir.to_string_lossy().into_owned())
}

/// Preview rows grouped the way the import screen reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QbCounts {
    pub found: usize,
    pub ready: usize,
    pub incomplete: usize,
    pub already: usize,
    pub unreadable: usize,
}

fn qb_incomplete(row: &QbPreviewRow) -> bool {
    row.missing_files > 0 || row.short_files > 0
}

pub fn qb_counts(rows: &[QbPreviewRow]) -> QbCounts {
    let mut counts = QbCounts {
        found: rows.len(),
        ..Default::default()
    };
    for row in rows {
        if row.error.is_some() {
            counts.unreadable += 1;
        } else if row.already_added {
            counts.already += 1;
        } else if qb_incomplete(row) {
            counts.incomplete += 1;
        } else {
            counts.ready += 1;
        }
    }
    counts
}

/// Info hashes to hand to `qb_import_execute`.
pub fn qb_selection(rows: &[QbPreviewRow], include_incomplete: bool) -> Vec<String> {
    rows.iter()
        .filter(|r| r.error.is_none() && !r.already_added)
        .filter(|r| include_incomplete || !qb_incomplete(r))
        .map(|r| r.info_hash.clone())
        .collect()
}

fn preview_row(plan: &ImportPlan, already_added: bool) -> QbPreviewRow {
    let resume = plan.fast_resume.as_ref();
    QbPreviewRow {
        info_hash: plan.info_hash.clone(),
        name: plan.name.clone(),
        torrent_path: plan.torrent_path.to_string_lossy().into_owned(),
        save_path: plan.save_path.clone(),
        content_root: plan.content_root.to_string_lossy().into_owned(),
        engine_layout_ok: plan.engine_layout_ok,
        already_added,
        paused: resume.is_some_and(|fr| fr.paused),
        category: resume.and_then(|fr| fr.category.clone()),
        tags: resume.and_then(|fr| fr.tags.clone()),
        total_files: plan.file_check.total,
        present_files: plan.file_check.present_full,
        missing_files: plan.file_check.missing.len(),
        short_files: plan.file_check.short.len(),
        issues: plan
            .issues
            .iter()
            .map(|issue| QbIssueRow {
                text: issue.to_string(),
                warning: !matches!(issue.severity(), Severity::Info),
            })
            .collect(),
        error: None,
    }
}

/// Folder override mapping a plan's content root into the engine layout:
/// `None` means the engine default already fits, `Some(".")` means flat
/// content directly under `save_path`, otherwise a path relative to it.
/// Roots outside `save_path` fall back to the engine default (their files
/// stay untouched; the torrent re-downloads).
pub fn qb_folder_override(plan: &ImportPlan) -> Option<String> {
    let save = Path::new(&plan.save_path);
    if plan.content_root.as_path() == save {
        return Some(".".to_owned());
    }
    if plan.content_root == save.join(crate::engine::data_folder_name(&plan.name, &plan.info_hash))
    {
        return None;
    }
    let rel = plan.content_root.strip_prefix(save).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            out.push(part);
        }
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    Some(out.to_string_lossy().into_owned())
}

/// Scan `backup_dir` without touching the engine, so callers can run it
/// outside their locks.
pub fn qb_scan(store: &Store, backup_dir: &str) -> Result<Vec<ImportEntry>, CmdError> {
    let fallback = store.load_settings().map_err(CmdError::from)?.save_path;
    let dir = resolve_qb_backup_dir(backup_dir);
    scan_backup_dir(&dir, &fallback).map_err(|e| bad_qbimport(e.to_string()))
}

pub fn qb_preview_rows<B: crate::engine::Backend>(
    engine: &Engine<B>,
    entries: Vec<ImportEntry>,
) -> Vec<QbPreviewRow> {
    let known: HashSet<String> = engine.jobs().iter().map(|job| job.id.clone()).collect();
    entries
        .into_iter()
        .map(|entry| match entry.result {
            Ok(plan) => {
                let already = known.contains(&plan.info_hash);
                preview_row(&plan, already)
            }
            Err(e) => QbPreviewRow {
                torrent_path: entry.torrent_path.to_string_lossy().into_owned(),
                error: Some(e.to_string()),
                ..Default::default()
            },
        })
        .collect()
}

pub fn qb_import_preview<B: crate::engine::Backend>(
    engine: &Engine<B>,
    store: &Store,
    backup_dir: &str,
) -> Result<Vec<QbPreviewRow>, CmdError> {
    Ok(qb_preview_rows(engine, qb_scan(store, backup_dir)?))
}

/// Re-scan `backup_dir` and add its plans; see `qb_add_entries`.
pub fn qb_import_execute<B: crate::engine::Backend + RememberSource>(
    engine: &mut Engine<B>,
    store: &Store,
    backup_dir: &str,
    selected: Option<&[String]>,
    include_incomplete: bool,
) -> Result<QbImportSummary, CmdError> {
    let entries = qb_scan(store, backup_dir)?;
    Ok(qb_add_entries(
        engine,
        entries,
        selected,
        include_incomplete,
    ))
}

/// Add scanned plans (only `selected` info hashes when given). Entries already
/// in the engine or duplicated inside the scan are skipped; corrupt `.torrent`
/// rows and per-add failures are reported and do not stop the rest. Plans whose
/// files went missing or short since the preview are skipped unless
/// `include_incomplete`. Needs only the engine, so callers scan outside locks.
pub fn qb_add_entries<B: crate::engine::Backend + RememberSource>(
    engine: &mut Engine<B>,
    entries: Vec<ImportEntry>,
    selected: Option<&[String]>,
    include_incomplete: bool,
) -> QbImportSummary {
    let mut summary = QbImportSummary::default();
    let known: HashSet<String> = engine.jobs().iter().map(|job| job.id.clone()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    for entry in entries {
        let plan = match entry.result {
            Ok(plan) => plan,
            Err(e) => {
                summary.failed += 1;
                summary
                    .problems
                    .push(format!("{}: {e}", entry.torrent_path.display()));
                continue;
            }
        };
        if selected.is_some_and(|want| !want.contains(&plan.info_hash)) {
            continue;
        }
        if known.contains(&plan.info_hash) || !seen.insert(plan.info_hash.clone()) {
            summary.skipped += 1;
            summary
                .problems
                .push(format!("{}: already in list", plan.info_hash));
            continue;
        }
        if !include_incomplete && qb_incomplete(&preview_row(&plan, false)) {
            summary.skipped += 1;
            summary.problems.push(format!(
                "{}: skipped, files changed since preview",
                plan.info_hash
            ));
            continue;
        }
        let output_dir = plan.save_path.clone();
        let folder = qb_folder_override(&plan);
        let paused = plan.fast_resume.as_ref().is_some_and(|fr| fr.paused);
        engine
            .backend()
            .remember_torrent_bytes(&plan.info_hash, plan.torrent_bytes.clone());
        match engine.add_import(
            plan.info_hash.clone(),
            plan.name.clone(),
            output_dir,
            folder,
            true,
            paused,
        ) {
            Ok(()) => {
                summary.added += 1;
            }
            Err(e) => {
                summary.failed += 1;
                summary.problems.push(format!("{}: {e}", plan.info_hash));
            }
        }
    }
    summary
}

/// The path to add for a file dropped on the window, if it is a torrent file.
pub fn dropped_torrent(path: &std::path::Path) -> Option<String> {
    let torrent = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"));
    (torrent && path.is_file()).then(|| path.to_string_lossy().into_owned())
}

/// Raw text from the Background settings section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuietInput {
    pub notify_complete: bool,
    pub notify_errors: bool,
    pub offer_copied_magnets: bool,
    pub minimize_to_tray: bool,
    pub start_with_windows: bool,
    pub disk_guard: bool,
    pub disk_min_mb: String,
    pub keep_awake: bool,
    pub stall_minutes: String,
    pub smart_queue: bool,
    pub warn_suspicious: bool,
    pub update_check: bool,
    pub blocklist_auto_update: bool,
    pub blocklist_update_days: String,
}

/// Validate and save the Background section. Only the fields of
/// `QuietPrefs` the form owns change; timestamps are kept.
pub fn apply_quiet(store: &Store, input: &QuietInput) -> Result<Settings, CmdError> {
    let disk_min_mb: u64 = input
        .disk_min_mb
        .trim()
        .parse()
        .map_err(|_| bad_settings("disk space", "must be a number of megabytes"))?;
    if disk_min_mb > 100_000_000 {
        return Err(bad_settings("disk space", "is far too large"));
    }
    let stall_minutes: u32 = input
        .stall_minutes
        .trim()
        .parse()
        .ok()
        .filter(|minutes| *minutes <= 1440)
        .ok_or_else(|| bad_settings("stalled downloads", "must be 0-1440 minutes"))?;
    let days: u32 = input
        .blocklist_update_days
        .trim()
        .parse()
        .map_err(|_| bad_settings("blocklist days", "must be a whole number"))?;
    if !(1..=365).contains(&days) {
        return Err(bad_settings("blocklist days", "must be 1-365"));
    }
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    let q = &mut settings.quiet;
    q.notify_complete = input.notify_complete;
    q.notify_choice_made = true;
    q.notify_errors = input.notify_errors;
    q.offer_copied_magnets = input.offer_copied_magnets;
    q.minimize_to_tray = input.minimize_to_tray;
    q.start_with_windows = input.start_with_windows;
    q.disk_guard = input.disk_guard;
    q.disk_min_mb = disk_min_mb;
    q.keep_awake = input.keep_awake;
    q.stall_minutes = stall_minutes;
    q.smart_queue = input.smart_queue;
    q.warn_suspicious = input.warn_suspicious;
    q.update_check = input.update_check;
    q.blocklist_auto_update = input.blocklist_auto_update;
    q.blocklist_update_days = days;
    store.save_settings(&settings).map_err(CmdError::from)?;
    Ok(settings)
}

/// One-click recommended blocklist: enable it, point at the preset URL and
/// turn on automatic refresh. Applies after a restart like other session
/// settings.
pub fn use_recommended_blocklist(store: &Store) -> Result<Settings, CmdError> {
    let mut settings = store.load_settings().map_err(CmdError::from)?;
    crate::blocklist::apply_recommended(&mut settings);
    save_settings(store, &settings)?;
    Ok(settings)
}

/// Start a job now, ignoring the queue limit.
pub fn force_start_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<(), CmdError> {
    refuse_missing(engine, id)?;
    engine.allow_on_metered(id);
    engine.force_start(id).map_err(CmdError::from)
}

/// Parse the limits popup (blank means "use the global setting") and apply
/// it to one torrent.
pub fn set_job_limits<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    down: &str,
    up: &str,
    ratio: &str,
) -> Result<crate::engine::TorrentLimits, CmdError> {
    let speed = |field: &str, v: &str| -> Result<u32, CmdError> {
        let v = v.trim();
        if v.is_empty() {
            return Ok(0);
        }
        let n: u32 = v
            .parse()
            .map_err(|_| bad_settings(field, "must be a whole number of KB/s"))?;
        if n > 10_000_000 {
            return Err(bad_settings(field, "is too large"));
        }
        Ok(n)
    };
    let ratio = {
        let v = ratio.trim();
        if v.is_empty() {
            0.0
        } else {
            let r: f32 = v
                .parse()
                .map_err(|_| bad_settings("ratio", "must be a number"))?;
            if !r.is_finite() || !(0.0..=1000.0).contains(&r) {
                return Err(bad_settings("ratio", "must be between 0 and 1000"));
            }
            r
        }
    };
    let limits = crate::engine::TorrentLimits {
        down_kbps: speed("download limit", down)?,
        up_kbps: speed("upload limit", up)?,
        ratio,
        // Not in this popup: keep what the show set.
        seed_minutes: engine.torrent_limits(id).seed_minutes,
    };
    engine
        .set_torrent_limits(id, limits)
        .map_err(CmdError::from)?;
    Ok(limits)
}

/// Preview Follow selection (PT-02 / PT-21). Reads only.
pub fn preview_follow(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &crate::following::FollowOptions,
    now: u64,
) -> Result<crate::following::FollowPreview, CmdError> {
    crate::following::preview_follow(store, feed_id, show, release, opts, now)
}

/// Confirm Follow and persist the approved cached releases + policy.
pub fn confirm_follow(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &crate::following::FollowOptions,
    now: u64,
) -> Result<(String, crate::following::FollowPreview), CmdError> {
    crate::following::confirm_follow(store, feed_id, show, release, opts, now)
}

/// [`preview_follow`] with the calendar's extra names and feed choice.
pub fn preview_follow_with(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &crate::following::FollowOptions,
    now: u64,
    extra: &crate::following::FollowExtra,
) -> Result<crate::following::FollowPreview, CmdError> {
    crate::following::preview_follow_with(store, feed_id, show, release, opts, now, extra)
}

/// [`confirm_follow`] with the calendar's extra names and feed choice.
pub fn confirm_follow_with(
    store: &Store,
    feed_id: &str,
    show: &str,
    release: &str,
    opts: &crate::following::FollowOptions,
    now: u64,
    extra: &crate::following::FollowExtra,
) -> Result<(String, crate::following::FollowPreview), CmdError> {
    crate::following::confirm_follow_with(store, feed_id, show, release, opts, now, extra)
}

/// Result of a Force recheck or repair.
#[derive(Debug, Clone, Serialize)]
pub struct RecheckOutcome {
    pub summary: String,
    pub verified_pieces: usize,
    pub missing_pieces: usize,
    pub damaged_pieces: usize,
    pub repaired: bool,
    pub complete: bool,
}

/// Verify a job's local files on demand. Repairs missing/damaged data by
/// re-admitting the job while preserving pause state, selection, priorities,
/// limits and force-start. Runs synchronously; callers with a UI should run
/// verification off the UI thread via the context/report split.
pub fn recheck_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
) -> Result<RecheckOutcome, CmdError> {
    let ctx = engine.recheck_context(id)?;
    let report =
        crate::verification::verify_torrent(&ctx.bytes, &ctx.content_dir, ctx.selected.as_ref())
            .map_err(|e| CmdError::new("verify_fail", e))?;
    apply_recheck(engine, &ctx, &report)
}

/// Apply a precomputed verification report to a job.
pub fn apply_recheck<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    ctx: &crate::engine::RecheckContext,
    report: &crate::verification::VerificationReport,
) -> Result<RecheckOutcome, CmdError> {
    let repaired = engine.apply_recheck(ctx, report)?;
    let mut summary = report.summary();
    if repaired {
        summary.push_str(" Repair started from existing files.");
    }
    Ok(RecheckOutcome {
        summary,
        verified_pieces: report.verified_pieces,
        missing_pieces: report.missing_pieces,
        damaged_pieces: report.damaged_pieces,
        repaired,
        complete: report.complete,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationMode {
    /// Copy, verify, commit, then remove originals.
    Move,
    /// Files already exist at the new location; verify and point there.
    AlreadyThere,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocationOutcome {
    pub message: String,
    pub new_dir: String,
    pub copied_files: usize,
}

fn lock_engine<B: crate::engine::Backend>(
    engine: &std::sync::Mutex<Engine<B>>,
) -> crate::lockcheck::Tracked<'_, Engine<B>> {
    crate::lockcheck::lock(crate::lockcheck::Lock::Engine, engine)
}

/// Set a job's location safely (PT-12). Copies and verifies without holding
/// any lock; the engine mutex is taken only for short context/plan/commit
/// steps. `store` may be a cheap clone so callers do not hold the store lock
/// during long I/O. `generation` says which torrent with that id was meant.
pub fn set_location<B: crate::engine::Backend>(
    engine: &std::sync::Mutex<Engine<B>>,
    store: &Store,
    id: &str,
    generation: u64,
    new_dir: &str,
    mode: LocationMode,
) -> Result<LocationOutcome, CmdError> {
    let new_dir = new_dir.trim();
    if new_dir.is_empty() {
        return Err(CmdError::new("bad_location", "choose a destination folder"));
    }
    let loc = {
        let engine = lock_engine(engine);
        engine.ensure_same(id, generation)?;
        engine.ensure_not_held(id)?;
        engine.location_context(id)?
    };
    let bytes = loc
        .bytes
        .as_ref()
        .ok_or_else(|| CmdError::new("not_ready", "torrent metadata is not available yet"))?;
    let selected = loc.selected.as_ref();
    let target_content = if loc.folder.is_empty() || loc.folder == "." {
        std::path::PathBuf::from(new_dir)
    } else {
        std::path::PathBuf::from(new_dir).join(&loc.folder)
    };
    let begin = || {
        let mut engine = lock_engine(engine);
        engine.ensure_same(id, generation)?;
        engine.relocate_begin(id, new_dir)
    };
    match mode {
        LocationMode::Move => {
            let _guard = crate::relocation::move_guard();
            let mut ticked = loc
                .files
                .iter()
                .enumerate()
                .filter(|(i, _)| selected.is_none_or(|set| set.contains(i)));
            if loc.files.is_empty()
                || loc.never_opened && !ticked.any(|(_, file)| loc.content_dir.join(file).exists())
            {
                return Err(CmdError::new(
                    "bad_location",
                    "this torrent has no local files to move yet",
                ));
            }
            let padding = crate::relocation::padding_indexes(bytes);
            // A single-file torrent may move into a subfolder of its current
            // output directory because the destination file itself is not a
            // source file. Multi-file jobs keep the stricter folder check.
            let file_collision = crate::relocation::destinations_overlap_sources(
                &loc.content_dir,
                &target_content,
                &loc.files,
                selected,
                Some(&padding),
            );
            if crate::relocation::paths_overlap(&loc.content_dir, &target_content)
                && !(loc.files.len() == 1 && !file_collision)
            {
                return Err(CmdError::new(
                    "bad_location",
                    "destination overlaps the current location",
                ));
            }
            // Check destination before taking the job offline so an obvious
            // collision leaves everything untouched.
            crate::relocation::ensure_destination_free(
                &target_content,
                &loc.files,
                selected,
                Some(&padding),
            )
            .map_err(|e| CmdError::new("bad_location", e))?;
            crate::reattach::settle_deletes(engine, id, new_dir);
            let plan = begin()?;
            let source = crate::relocation::VerifySource {
                bytes,
                selected,
                kept: &plan.kept,
                had: plan.had.as_deref(),
            };
            let mut journal = match crate::relocation::copy_and_verify(
                store,
                id,
                &plan.old_base,
                &plan.new_base,
                &plan.files,
                Some(&source),
                &plan.new_output_dir,
            ) {
                Ok(j) => j,
                Err(e) => {
                    let _ = lock_engine(engine).relocate_finish(&plan, Err(e.clone()));
                    return Err(CmdError::new("move_failed", e));
                }
            };
            let copied = journal.copied.len();
            if let Err(e) = crate::relocation::mark_committing(store, &mut journal) {
                let _ = lock_engine(engine).relocate_finish(&plan, Err(e.clone()));
                crate::relocation::roll_back(store, &journal);
                return Err(CmdError::new("move_failed", e));
            }
            let finish = { lock_engine(engine).relocate_finish(&plan, Ok(())) };
            match finish {
                None => {
                    // Build history paths from the pre-move file list: after
                    // the move the job may have no backend handle left.
                    if let Err(e) = crate::relocation::commit_and_cleanup(store, journal) {
                        let history_note =
                            match note_job_location_at(store, id, &plan.new_base, &loc.files) {
                                Ok(_) => String::new(),
                                Err(he) => {
                                    log::warn!(
                                        "history: cannot save moved location for job {id}: {}",
                                        he.message
                                    );
                                    format!(" (episode history could not be saved: {})", he.message)
                                }
                            };
                        return Err(CmdError::new("move_cleanup", format!("{e}{history_note}")));
                    }
                    let history_warning =
                        match note_job_location_at(store, id, &plan.new_base, &loc.files) {
                            Ok(_) => String::new(),
                            Err(he) => {
                                log::warn!(
                                    "history: cannot save moved location for job {id}: {}",
                                    he.message
                                );
                                format!(
                                    " Warning: episode history could not be saved: {}",
                                    he.message
                                )
                            }
                        };
                    Ok(LocationOutcome {
                        message: format!(
                            "Moved to {new_dir}. {copied} file(s) copied, verified and committed.{history_warning}"
                        ),
                        new_dir: new_dir.to_owned(),
                        copied_files: copied,
                    })
                }
                Some(e) => {
                    // Engine failed to reattach at the new folder: roll back
                    // the staged destination and keep the originals.
                    crate::relocation::roll_back(store, &journal);
                    Err(CmdError::new("move_failed", e))
                }
            }
        }
        LocationMode::AlreadyThere => {
            if crate::relocation::normalize_path(&loc.content_dir)
                == crate::relocation::normalize_path(&target_content)
            {
                return Err(CmdError::new("bad_location", "already in that folder"));
            }
            let report = crate::verification::verify_torrent(bytes, &target_content, selected)
                .map_err(|e| CmdError::new("verify_fail", e))?;
            if !report.complete {
                return Err(CmdError::new(
                    "verify_fail",
                    format!(
                        "Files at the destination are not complete: {}. The current location was kept.",
                        report.summary()
                    ),
                ));
            }
            let padding = crate::relocation::padding_indexes(bytes);
            crate::relocation::safe_to_open(&report, &padding, &target_content)
                .map_err(|e| CmdError::new("verify_fail", e))?;
            crate::reattach::settle_deletes(engine, id, new_dir);
            let plan = begin()?;
            let finish = { lock_engine(engine).relocate_finish(&plan, Ok(())) };
            match finish {
                None => {
                    let history_warning =
                        match note_job_location_at(store, id, &plan.new_base, &plan.files) {
                            Ok(_) => String::new(),
                            Err(he) => {
                                log::warn!(
                                    "history: cannot save moved location for job {id}: {}",
                                    he.message
                                );
                                format!(
                                    " Warning: episode history could not be saved: {}",
                                    he.message
                                )
                            }
                        };
                    Ok(LocationOutcome {
                        message: format!("Now using existing files at {new_dir}.{history_warning}"),
                        new_dir: new_dir.to_owned(),
                        copied_files: 0,
                    })
                }
                Some(e) => Err(CmdError::new("move_failed", e)),
            }
        }
    }
}

/// Finish or roll back a relocation interrupted by a crash.
pub fn recover_relocation(store: &Store) -> Result<Option<String>, CmdError> {
    Ok(crate::relocation::recover_pending(store)?)
}

pub const TRAY_TOOLTIP_LOCKED: &str = "PixelTorrent — Locked";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockInfo {
    pub enabled: bool,
    pub damaged: bool,
}

fn lock_cmd_error(e: crate::applock::LockError) -> CmdError {
    let code = match &e {
        crate::applock::LockError::PinEmpty => "pin_empty",
        crate::applock::LockError::PinMismatch => "pin_mismatch",
        crate::applock::LockError::WrongPin => "wrong_pin",
        crate::applock::LockError::AlreadyEnabled | crate::applock::LockError::NotEnabled => {
            "lock_state"
        }
        crate::applock::LockError::Damaged(_) => "lock_damaged",
        crate::applock::LockError::Io(_) => "lock_io",
    };
    CmdError::new(code, e.to_string())
}

pub fn lock_status(store: &Store) -> LockInfo {
    let status = crate::applock::read_status(&store.lock_file_path());
    LockInfo {
        enabled: status.enabled(),
        damaged: status.damaged(),
    }
}

pub fn lock_enable(store: &Store, pin: &str, confirm: &str) -> Result<(), CmdError> {
    crate::applock::enable(&store.lock_file_path(), pin, confirm).map_err(lock_cmd_error)
}

pub fn lock_change(store: &Store, current: &str, new: &str, confirm: &str) -> Result<(), CmdError> {
    crate::applock::change(&store.lock_file_path(), current, new, confirm).map_err(lock_cmd_error)
}

pub fn lock_disable(store: &Store, current: &str) -> Result<(), CmdError> {
    crate::applock::disable(&store.lock_file_path(), current).map_err(lock_cmd_error)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlockResult {
    Unlocked,
    WrongPin,
    Damaged,
    NotEnabled,
}

pub fn lock_verify(store: &Store, pin: &str) -> UnlockResult {
    match crate::applock::read_status(&store.lock_file_path()) {
        crate::applock::LockStatus::Absent => UnlockResult::NotEnabled,
        crate::applock::LockStatus::Damaged => UnlockResult::Damaged,
        crate::applock::LockStatus::Locked(rec) => {
            if crate::applock::verify(&rec, pin) {
                UnlockResult::Unlocked
            } else {
                UnlockResult::WrongPin
            }
        }
    }
}

/// Plain click: select only `id`.
pub fn selection_plain(id: &str) -> Vec<String> {
    if id.is_empty() {
        Vec::new()
    } else {
        vec![id.to_owned()]
    }
}

/// Ctrl+click: toggle `id` in the selection.
pub fn selection_toggle(ids: &[String], id: &str) -> Vec<String> {
    if id.is_empty() {
        return ids.to_vec();
    }
    let mut out: Vec<String> = ids.to_vec();
    if let Some(pos) = out.iter().position(|x| x == id) {
        out.remove(pos);
    } else {
        out.push(id.to_owned());
    }
    out
}

/// Shift+click: every id between `anchor` and `target` in the shown order.
pub fn selection_range(shown: &[String], anchor: &str, target: &str) -> Vec<String> {
    let (Some(a), Some(b)) = (
        shown.iter().position(|x| x == anchor),
        shown.iter().position(|x| x == target),
    ) else {
        return selection_plain(target);
    };
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    shown[lo..=hi].to_vec()
}

/// Ctrl+A: every shown id.
pub fn selection_all(shown: &[String]) -> Vec<String> {
    shown.to_vec()
}

/// Keep only selected ids that are still shown and present.
pub fn selection_retain(ids: &[String], shown: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| shown.iter().any(|s| s == *id))
        .cloned()
        .collect()
}

/// Torrent table selection: stable ids, the shift-range anchor, and the id
/// whose details are shown (only when exactly one torrent is selected).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub ids: Vec<String>,
    pub anchor: Option<String>,
    pub detail: Option<String>,
}

impl Selection {
    /// Left click on the row `id`; `shown` are the rows on screen, in order.
    pub fn click(&mut self, shown: &[String], id: &str, toggle: bool, range: bool) {
        if range {
            let anchor = self.anchor.get_or_insert_with(|| id.to_owned());
            self.ids = selection_range(shown, anchor, id);
        } else {
            self.ids = if toggle {
                selection_toggle(&self.ids, id)
            } else {
                selection_plain(id)
            };
            self.anchor = Some(id.to_owned());
        }
        self.set_detail();
    }

    /// Right click: a row outside the selection becomes the selection, however
    /// the row looked.
    pub fn menu(&mut self, id: &str) {
        if !self.ids.iter().any(|selected| selected == id) {
            self.click(&[], id, false, false);
        }
    }

    pub fn all(&mut self, shown: &[String]) {
        self.ids = selection_all(shown);
        if !self.anchor.as_ref().is_some_and(|a| self.ids.contains(a)) {
            self.anchor = self.ids.first().cloned();
        }
        self.set_detail();
    }

    /// Drop what is not on screen any more.
    pub fn prune(&mut self, shown: &[String]) {
        let kept = selection_retain(&self.ids, shown);
        if kept != self.ids {
            self.ids = kept;
            if !self.anchor.as_ref().is_some_and(|a| self.ids.contains(a)) {
                self.anchor = self.ids.last().cloned();
            }
        }
        self.set_detail();
    }

    fn set_detail(&mut self) {
        self.detail = (self.ids.len() == 1).then(|| self.ids[0].clone());
    }
}

/// A torrent the user chose, by id and `Engine::generation`.
pub type ChosenJob = (String, u64);

/// `ids` as they are in the list now, for work that is done later.
pub fn chosen_jobs<B: crate::engine::Backend>(
    engine: &Engine<B>,
    ids: &[String],
) -> Vec<ChosenJob> {
    ids.iter()
        .filter_map(|id| Some((id.clone(), engine.generation(id)?)))
        .collect()
}

/// The torrents to ask about before a removal, with the names to list. One that
/// left the list meanwhile is not asked about.
pub fn removal_choice<B: crate::engine::Backend>(
    engine: &Engine<B>,
    ids: &[String],
) -> (Vec<ChosenJob>, Vec<String>) {
    let jobs = engine.jobs();
    let chosen = chosen_jobs(engine, ids);
    let name = |(id, _): &ChosenJob| jobs.iter().find(|j| &j.id == id).map(|j| j.name.clone());
    let names = chosen.iter().filter_map(name).collect();
    (chosen, names)
}

/// Status line after Recheck: a single torrent shows its own result.
pub fn recheck_summary(checked: &[RecheckOutcome], errors: &[CmdError]) -> String {
    match (checked, errors) {
        ([one], []) => one.summary.clone(),
        ([], [error]) => format!("Force recheck failed: {}", error.message),
        _ => bulk_summary("Rechecked", checked.len(), errors),
    }
}

/// Summary line for a bulk action that kept going after failures.
pub fn bulk_summary(verb: &str, changed: usize, errors: &[CmdError]) -> String {
    let total = changed + errors.len();
    if errors.is_empty() {
        format!(
            "{verb} {total} torrent{}",
            if total == 1 { "" } else { "s" }
        )
    } else {
        let first = errors
            .first()
            .map(|e| e.message.as_str())
            .unwrap_or_default();
        format!(
            "{verb} {changed} of {total}; {} failed: {first}",
            errors.len()
        )
    }
}

/// Assign or remove one tag on every selected torrent in one save.
pub fn set_jobs_tag(store: &Store, ids: &[String], tag: &str, assign: bool) -> BulkOutcome {
    // Nothing is tagged unless it is saved, so one failure counts for all.
    let all_failed = |error: CmdError| BulkOutcome {
        changed: 0,
        errors: vec![error; ids.len()],
    };
    let mut tags = match store.load_tags() {
        Ok(tags) => tags,
        Err(e) => return all_failed(e.into()),
    };
    let mut outcome = BulkOutcome::default();
    if assign {
        let name = match tags.create(tag) {
            Ok(name) => name,
            Err(e) => return all_failed(CmdError::new("bad_tag", e.to_string())),
        };
        for id in ids {
            match tags.assign(id, &name) {
                Ok(_) => outcome.changed += 1,
                Err(e) => outcome.errors.push(CmdError::new("bad_tag", e.to_string())),
            }
        }
    } else {
        for id in ids {
            if tags.unassign(id, tag) {
                outcome.changed += 1;
            }
        }
    }
    if outcome.changed > 0 {
        if let Err(e) = store.save_tags(&tags) {
            return all_failed(e.into());
        }
    }
    outcome
}

/// Create a tag if needed and assign it to every selected torrent.
pub fn create_jobs_tag(
    store: &Store,
    ids: &[String],
    tag: &str,
) -> Result<(String, usize), CmdError> {
    let mut tags = store.load_tags()?;
    let name = tags
        .create(tag)
        .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
    let mut assigned = 0;
    for id in ids {
        tags.assign(id, &name)
            .map_err(|e| CmdError::new("bad_tag", e.to_string()))?;
        assigned += 1;
    }
    store.save_tags(&tags)?;
    Ok((name, assigned))
}
