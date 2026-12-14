use crate::peersession::ListedFile;
use crate::store::{Settings, Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;

#[derive(Debug)]
pub enum EngineError {
    UnknownId(String),
    Duplicate(String),
    BadResume(String),
    Backend(String),
    Store(StoreError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::UnknownId(id) => write!(f, "unknown job: {id}"),
            EngineError::Duplicate(id) => write!(f, "job already exists: {id}"),
            EngineError::BadResume(id) => write!(f, "unreadable resume for job: {id}"),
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
}

#[derive(Debug, Clone, Copy)]
pub struct EngineCaps {
    pub per_torrent: u32,
    pub total: u32,
    pub max_active: u32,
}

impl From<&Settings> for EngineCaps {
    fn from(s: &Settings) -> Self {
        Self {
            per_torrent: s.per_torrent_cap,
            total: s.total_cap,
            max_active: s.max_active,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TorrentStats {
    pub size_bytes: u64,
    pub downloaded_bytes: u64,
    pub down_speed: u64,
    pub up_speed: u64,
    pub peers: u32,
}

pub trait Backend {
    type Handle: Clone;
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
    fn set_output_dir(&mut self, infohash: &str, dir: String);
    fn source_data(&self, infohash: &str) -> Option<Vec<u8>>;
    fn file_list(&self, handle: &Self::Handle) -> Option<Vec<ListedFile>>;
    fn current_only(&self, handle: &Self::Handle) -> Option<Vec<usize>>;
    fn set_only_files(&mut self, handle: &Self::Handle, only: &HashSet<usize>);
    fn stats(&self, handle: &Self::Handle) -> TorrentStats;
    fn resume_data(&self, handle: &Self::Handle) -> Vec<u8>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeFile {
    name: String,
    backend: Option<serde_json::Value>,
    #[serde(default)]
    output_dir: Option<String>,
}

struct JobEntry<H> {
    name: String,
    output_dir: String,
    state: JobState,
    error: Option<String>,
    handle: Option<H>,
    stats: TorrentStats,
}

pub struct Engine<B: Backend> {
    backend: B,
    store: Store,
    caps: EngineCaps,
    jobs: HashMap<String, JobEntry<B::Handle>>,
    pending_only: HashMap<String, HashSet<usize>>,
    order: Vec<String>,
}

impl<B: Backend> Engine<B> {
    pub fn new(backend: B, store: Store, caps: EngineCaps) -> Self {
        Self {
            backend,
            store,
            caps,
            jobs: HashMap::new(),
            pending_only: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn active_count(&self) -> usize {
        self.jobs
            .values()
            .filter(|j| j.state == JobState::Active)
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
        if let Some(dir) = resume.as_ref().and_then(|r| r.output_dir.clone()) {
            if !dir.is_empty() {
                self.backend.set_output_dir(id, dir);
            }
        }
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
        Ok(())
    }

    fn admit(&mut self) {
        while self.active_count() < self.caps.max_active as usize {
            let next = self
                .order
                .iter()
                .find(|id| {
                    self.jobs
                        .get(*id)
                        .is_some_and(|j| j.state == JobState::Queued)
                })
                .cloned();
            match next {
                Some(id) => {
                    if let Err(e) = self.admit_one(&id, None) {
                        if let Some(job) = self.jobs.get_mut(&id) {
                            job.state = JobState::Error;
                            job.error = Some(e.to_string());
                        }
                    }
                }
                None => break,
            }
        }
        self.rebalance();
    }

    fn rebalance(&mut self) {
        let actives: Vec<String> = self
            .order
            .iter()
            .filter(|id| {
                self.jobs
                    .get(*id)
                    .is_some_and(|j| j.state == JobState::Active)
            })
            .cloned()
            .collect();
        let n = actives.len().max(1) as u32;
        let limit = self.caps.per_torrent.min(self.caps.total / n);
        for id in actives {
            if let Some(handle) = self.jobs.get(&id).and_then(|j| j.handle.clone()) {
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
        if self.jobs.contains_key(&infohash) {
            return Err(EngineError::Duplicate(infohash));
        }
        if !output_dir.is_empty() {
            self.backend.set_output_dir(&infohash, output_dir.clone());
        }
        self.order.push(infohash.clone());
        self.jobs.insert(
            infohash,
            JobEntry {
                name,
                output_dir,
                state: JobState::Queued,
                error: None,
                handle: None,
                stats: TorrentStats::default(),
            },
        );
        self.admit();
        Ok(())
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
        let file = ResumeFile {
            name: job.name.clone(),
            output_dir: if job.output_dir.is_empty() {
                None
            } else {
                Some(job.output_dir.clone())
            },
            backend,
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        self.store.save_resume(id, &bytes)?;
        Ok(())
    }

    pub fn pause(&mut self, id: &str) -> Result<(), EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        match job.state {
            JobState::Active => {
                self.save_job_resume(id, job)?;
                let job = self.jobs.get_mut(id).expect("checked above");
                if let Some(handle) = &job.handle {
                    self.backend.pause_torrent(handle)?;
                }
                job.state = JobState::Paused;
                self.admit();
                Ok(())
            }
            JobState::Queued => {
                self.jobs.get_mut(id).expect("checked above").state = JobState::Paused;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn resume(&mut self, id: &str) -> Result<(), EngineError> {
        if !self.jobs.contains_key(id) {
            return Err(EngineError::UnknownId(id.to_owned()));
        }
        if self
            .jobs
            .get(id)
            .is_some_and(|j| j.state == JobState::Paused)
        {
            self.order.retain(|other| other != id);
            self.order.push(id.to_owned());
            self.jobs.get_mut(id).expect("checked above").state = JobState::Queued;
            self.admit();
        }
        Ok(())
    }

    pub fn file_list(&self, id: &str) -> Result<Option<Vec<ListedFile>>, EngineError {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        Ok(job
            .handle
            .as_ref()
            .and_then(|handle| self.backend.file_list(handle)))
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
        Ok(())
    }

    pub fn remove(&mut self, id: &str, delete_data: bool) -> Result<(), EngineError> {
        let job = self
            .jobs
            .get(id)
            .ok_or_else(|| EngineError::UnknownId(id.to_owned()))?;
        if let Some(handle) = &job.handle {
            self.backend.remove_torrent(handle)?;
        }
        self.store.remove_resume(id)?;
        if delete_data {
            let target = if job.output_dir.is_empty() {
                let settings = self.store.load_settings()?;
                if settings.save_path.is_empty() {
                    String::new()
                } else {
                    settings.save_path.clone()
                }
            } else {
                job.output_dir.clone()
            };
            if !target.is_empty() {
                Self::safe_remove_dir(&target, &job.name)?;
            }
        }
        self.jobs.remove(id);
        self.order.retain(|other| other != id);
        self.rebalance();
        Ok(())
    }

    fn safe_remove_dir(save_path: &str, name: &str) -> Result<(), EngineError> {
        let target = std::path::Path::new(save_path).join(name);
        if !target.exists() {
            return Ok(());
        }
        let base = std::fs::canonicalize(save_path).map_err(StoreError::Io)?;
        let canon = std::fs::canonicalize(&target).map_err(StoreError::Io)?;
        if canon != base && canon.starts_with(&base) {
            std::fs::remove_dir_all(&canon).map_err(StoreError::Io)?;
        }
        Ok(())
    }

    pub fn save_all(&mut self) -> Result<(), EngineError> {
        let ids: Vec<String> = self.order.clone();
        for id in ids {
            let job = self.jobs.get(&id).expect("collected above");
            self.save_job_resume(&id, job)?;
        }
        Ok(())
    }

    pub fn load_resumes(&mut self) -> Result<(), EngineError> {
        let mut pending = Vec::new();
        for id in self.store.list_resumes()? {
            if self.jobs.contains_key(&id) {
                continue;
            }
            let bytes = self.store.load_resume(&id)?;
            let file: ResumeFile =
                serde_json::from_slice(&bytes).map_err(|_| EngineError::BadResume(id.clone()))?;
            pending.push((id, file));
        }
        for (id, file) in pending {
            self.order.push(id.clone());
            self.jobs.insert(
                id.clone(),
                JobEntry {
                    name: file.name.clone(),
                    output_dir: file.output_dir.clone().unwrap_or_default(),
                    state: JobState::Queued,
                    error: None,
                    handle: None,
                    stats: TorrentStats::default(),
                },
            );
            if self.active_count() < self.caps.max_active as usize {
                if let Err(e) = self.admit_one(&id, Some(file)) {
                    if let Some(job) = self.jobs.get_mut(&id) {
                        job.state = JobState::Error;
                        job.error = Some(e.to_string());
                    }
                }
            }
        }
        self.rebalance();
        Ok(())
    }

    pub fn tick(&mut self) {
        for id in self.order.clone() {
            let handle = self.jobs.get(&id).and_then(|j| j.handle.clone());
            if let Some(handle) = handle {
                let stats = self.backend.stats(&handle);
                if let Some(job) = self.jobs.get_mut(&id) {
                    if job.state == JobState::Active
                        && stats.size_bytes > 0
                        && stats.downloaded_bytes >= stats.size_bytes
                    {
                        job.state = JobState::Done;
                    }
                    job.stats = stats;
                }
            }
        }
        self.admit();
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.order
            .iter()
            .filter_map(|id| {
                let job = self.jobs.get(id)?;
                let live = matches!(job.state, JobState::Active | JobState::Done);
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
                Some(Job {
                    id: id.clone(),
                    name: job.name.clone(),
                    size_bytes: if live { stats.size_bytes } else { 0 },
                    progress: if live { progress } else { 0.0 },
                    down_speed: if live { stats.down_speed } else { 0 },
                    up_speed: if live { stats.up_speed } else { 0 },
                    peers: if live { stats.peers } else { 0 },
                    eta_secs,
                    state: job.state,
                    error: job.error.clone(),
                })
            })
            .collect()
    }
}
