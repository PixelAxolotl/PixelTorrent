use crate::engine::{Engine, EngineError, Job};
use crate::store::{Feed, Settings, Store, StoreError};
use serde::Serialize;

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

pub fn add_magnet<B: crate::engine::Backend>(
    engine: &mut Engine<B>,
    link: &str,
    save_dir: &str,
) -> Result<String, CmdError> {
    let (id, name) = decode_magnet(link)?;
    let name = intake_name(name, &id).map_err(bad_magnet)?;
    match engine.add(id.clone(), name, save_dir.to_owned()) {
        Ok(()) => Ok(id),
        Err(EngineError::Duplicate(_)) => Ok(id),
        Err(e) => Err(e.into()),
    }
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
    match engine.add(id.clone(), name, save_dir.to_owned()) {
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

pub fn list_files<B: crate::engine::Backend>(
    engine: &Engine<B>,
    id: &str,
) -> Result<Vec<crate::peersession::ListedFile>, CmdError> {
    Ok(engine.file_list(id).map_err(CmdError::from)?.unwrap_or_default())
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

pub fn add_feed(store: &Store, url: &str, filter: &str) -> Result<String, CmdError> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    let host_ok = rest.is_some_and(|r| !r.split(['/', '?', '#']).next().unwrap_or("").is_empty());
    if !host_ok {
        return Err(bad_url("feed url must be an http(s) url with a host"));
    }
    let feed = Feed::new(url, filter);
    let id = feed.id.clone();
    store.add_feed(&feed).map_err(CmdError::from)?;
    Ok(id)
}

pub fn remove_feed(store: &Store, id: &str) -> Result<bool, CmdError> {
    store.remove_feed(id).map_err(CmdError::from)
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
    store.save_settings(settings).map_err(CmdError::from)
}
