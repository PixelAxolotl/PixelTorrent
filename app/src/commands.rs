use crate::engine::{AddOptions, Engine, EngineError, Job, JobDetails};
use crate::store::{CachedEntry, Feed, Settings, Store, StoreError};
use serde::Serialize;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CmdError {
    pub code: String,
    pub message: String,
}

impl CmdError {
    fn new(code: &str, message: impl Into<String>) -> Self {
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

fn bad_magnet(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_magnet", msg)
}

fn bad_file(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_file", msg)
}

fn bad_url(msg: impl Into<String>) -> CmdError {
    CmdError::new("bad_url", msg)
}

fn bad_settings(field: &str, msg: &str) -> CmdError {
    CmdError::new("bad_settings", format!("{field}: {msg}"))
}

fn decode_magnet(link: &str) -> Result<(String, Option<String>), CmdError> {
    if !link.starts_with("magnet:?xt=") {
        return Err(bad_magnet("link must start with magnet:?xt="));
    }
    let magnet =
        librqbit::Magnet::parse(link).map_err(|_| bad_magnet("unparseable magnet link"))?;
    match magnet.as_id20() {
        Some(id) => Ok((id.as_string(), magnet.name)),
        None => Err(bad_magnet("magnet has no 40-hex v1 info hash")),
    }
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

pub fn resolve_save_dir(settings: &Settings, override_dir: Option<&str>) -> String {
    for cand in [override_dir.unwrap_or(""), &settings.last_used_dir] {
        if !cand.trim().is_empty() {
            return cand.to_owned();
        }
    }
    settings.save_path.clone()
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
        std::path::Path::new(source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| source.to_owned())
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
    }
}

/// Raw text fields from the settings page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsInput {
    pub poll_secs: String,
    pub save_path: String,
    pub down_cap: String,
    pub up_cap: String,
    pub share_ratio: String,
    pub tracker_url: String,
}

/// Parse the settings form over the stored settings, validate, persist, and
/// apply the live effects (speed caps, share ratio). Errors leave the stored
/// settings untouched.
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
    settings.share_ratio = parse_f32("share-ratio", &input.share_ratio)?;
    settings.tracker_list_url = input.tracker_url.clone();
    save_settings(store, &settings)?;
    engine
        .backend()
        .apply_caps(settings.down_cap_kbps, settings.up_cap_kbps);
    engine.set_share_ratio(settings.share_ratio);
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

pub fn stage_torrent_bytes<B: crate::engine::Backend>(
    engine: &Engine<B>,
    bytes: &[u8],
) -> Result<StagedAdd, CmdError> {
    let meta =
        librqbit::torrent_from_bytes(bytes).map_err(|_| bad_file("invalid .torrent data"))?;
    let id = meta.info_hash.as_string();
    check_duplicate(engine, &id)?;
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
) -> Result<String, CmdError> {
    let opts = AddOptions {
        only_files: only.filter(|set| !set.is_empty()),
        ..Default::default()
    };
    commit_torrent_bytes_with(engine, bytes, save_dir, opts)
}

pub fn check_magnet_new<B: crate::engine::Backend>(
    engine: &Engine<B>,
    link: &str,
) -> Result<String, CmdError> {
    let (id, _) = decode_magnet(link)?;
    check_duplicate(engine, &id)?;
    Ok(id)
}

pub fn add_magnet_with<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    link: &str,
    save_dir: &str,
    opts: AddOptions,
) -> Result<String, CmdError> {
    let (id, name) = decode_magnet(link)?;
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
) -> Result<String, CmdError> {
    add_magnet_with(engine, link, save_dir, AddOptions::default())
}

pub fn add_file<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    path: &str,
    save_dir: &str,
) -> Result<String, CmdError> {
    if !path.ends_with(".torrent") {
        return Err(bad_file("file must end with .torrent"));
    }
    let bytes = std::fs::read(path).map_err(|_| bad_file("unreadable .torrent file"))?;
    add_torrent_bytes(engine, &bytes, save_dir)
}

pub fn add_torrent_bytes<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
) -> Result<String, CmdError> {
    add_torrent_bytes_with(engine, bytes, save_dir, AddOptions::default())
}

fn add_torrent_bytes_with<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    bytes: &[u8],
    save_dir: &str,
    opts: AddOptions,
) -> Result<String, CmdError> {
    let meta =
        librqbit::torrent_from_bytes(bytes).map_err(|_| bad_file("invalid .torrent data"))?;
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
    engine.resume(id).map_err(CmdError::from)
}

pub fn remove_job<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    id: &str,
    delete_data: bool,
) -> Result<(), CmdError> {
    engine.remove(id, delete_data).map_err(CmdError::from)
}

pub fn list_jobs<B: crate::engine::Backend>(engine: &Engine<B>) -> Result<Vec<Job>, CmdError> {
    Ok(engine.jobs())
}

pub fn details_job<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<JobDetails, CmdError> {
    engine.details(id).map_err(CmdError::from)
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

pub fn add_feed(
    store: &Store,
    url: &str,
    filter: &str,
    episodes: &str,
    must: &str,
    must_not: &str,
    rule_dir: &str,
) -> Result<String, CmdError> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    let host_ok = rest.is_some_and(|r| !r.split(['/', '?', '#']).next().unwrap_or("").is_empty());
    if !host_ok {
        return Err(bad_url("feed url must be an http(s) url with a host"));
    }
    let mut feed = Feed::new(url, filter);
    feed.episodes = episodes.to_owned();
    feed.must = must.to_owned();
    feed.must_not = must_not.to_owned();
    feed.rule_dir = rule_dir.to_owned();
    // New filter fields are validated by use, not by add: a bad episode
    // spec fails closed at poll time with a visible feed error.
    let id = feed.id.clone();
    store.add_feed(&feed).map_err(CmdError::from)?;
    Ok(id)
}

pub fn remove_feed(store: &Store, id: &str) -> Result<bool, CmdError> {
    store.remove_feed(id).map_err(CmdError::from)
}

pub fn search_entries(store: &Store, query: &str) -> Result<Vec<CachedEntry>, CmdError> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for (_, entries) in store.load_all_entry_caches().map_err(CmdError::from)? {
        for e in entries {
            if e.title.to_lowercase().contains(&needle) {
                hits.push(e);
            }
        }
    }
    hits.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.title.cmp(&b.title)));
    Ok(hits)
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
            "must be at least per_torrent_cap",
        ));
    }
    if !(1..=50).contains(&settings.max_active) {
        return Err(bad_settings("max_active", "must be 1-50"));
    }
    if settings.save_path.trim().is_empty() {
        return Err(bad_settings("save_path", "must be non-empty"));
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
    if !(0.0..=100.0).contains(&settings.share_ratio) {
        return Err(bad_settings("share_ratio", "must be 0-100"));
    }
    store.save_settings(settings).map_err(CmdError::from)
}
