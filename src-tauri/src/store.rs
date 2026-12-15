use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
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
    // Manual queue order (job ids, top first); unknown ids append at end.
    #[serde(default)]
    pub queue_order: Vec<String>,
}

fn default_tracker_list_url() -> String {
    crate::trackers::DEFAULT_TRACKER_LIST_URL.to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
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
            queue_order: Vec::new(),
        }
    }
}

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
    pub filter: String,
    #[serde(default)]
    pub episodes: String,
    #[serde(default)]
    pub must: String,
    #[serde(default)]
    pub must_not: String,
    #[serde(default)]
    pub rule_dir: String,
    pub last_seen: Option<u64>,
    pub seen: Vec<String>,
}

impl Feed {
    pub fn new(url: &str, filter: &str) -> Self {
        Self {
            id: feed_id(url),
            url: url.to_owned(),
            filter: filter.to_owned(),
            episodes: String::new(),
            must: String::new(),
            must_not: String::new(),
            rule_dir: String::new(),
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

    fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
        if path.exists() {
            fs::copy(path, Self::backup_path(path))?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), StoreError> {
        if !settings.save_path.is_empty() {
            fs::create_dir_all(&settings.save_path)?;
        }
        let bytes = serde_json::to_vec_pretty(settings)?;
        Self::write_atomic(&self.settings_path(), &bytes)
    }

    pub fn load_settings(&self) -> Result<Settings, StoreError> {
        match Self::read_optional(&self.settings_path())? {
            None => Ok(Settings::default()),
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt {
                path: self.settings_path(),
            }),
        }
    }

    fn load_feed_map(&self) -> Result<BTreeMap<String, Feed>, StoreError> {
        match Self::read_optional(&self.feeds_path())? {
            None => Ok(BTreeMap::new()),
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt {
                path: self.feeds_path(),
            }),
        }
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

    pub fn remove_feed(&self, id: &str) -> Result<bool, StoreError> {
        let mut map = self.load_feed_map()?;
        if map.remove(id).is_none() {
            return Ok(false);
        }
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic(&self.feeds_path(), &bytes)?;
        Ok(true)
    }

    /// Manual queue order (job ids, top first). Lives in settings.json;
    /// ids the queue doesn't know append at the end on load.
    pub fn load_queue(&self) -> Result<Vec<String>, StoreError> {
        Ok(self.load_settings()?.queue_order)
    }

    pub fn save_queue(&self, order: &[String]) -> Result<(), StoreError> {
        let mut settings = self.load_settings()?;
        settings.queue_order = order.to_vec();
        self.save_settings(&settings)
    }

    fn cache_path(&self) -> PathBuf {
        self.dir.join("search_cache.json")
    }

    fn load_cache_map(&self) -> Result<BTreeMap<String, Vec<CachedEntry>>, StoreError> {
        match Self::read_optional(&self.cache_path())? {
            None => Ok(BTreeMap::new()),
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| StoreError::Corrupt {
                path: self.cache_path(),
            }),
        }
    }

    /// Merge entries into a feed's search cache keyed by entry key, capping
    /// at 200 per feed and evicting the oldest by time.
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
        if list.len() > 200 {
            list.sort_by_key(|e| e.time);
            list.drain(..list.len() - 200);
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
            fs::copy(&path, &bak)?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, data)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn load_resume(&self, infohash: &str) -> Result<Vec<u8>, StoreError> {
        check_infohash(infohash)?;
        let path = self.resume_path(infohash);
        match Self::read_optional(&path)? {
            None => Err(StoreError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no resume for {infohash}"),
            ))),
            Some(bytes) => {
                serde_json::from_slice::<serde_json::Value>(&bytes)
                    .map_err(|_| StoreError::Corrupt { path: path.clone() })?;
                Ok(bytes)
            }
        }
    }

    pub fn remove_resume(&self, infohash: &str) -> Result<(), StoreError> {
        check_infohash(infohash)?;
        match fs::remove_file(self.resume_path(infohash)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Io(e)),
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
