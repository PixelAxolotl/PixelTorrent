use crate::engine::{AddSpec, Backend, EngineError, TorrentStats as EngineStats};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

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

pub fn list_files_from_bytes(bytes: &[u8]) -> Result<Vec<ListedFile>, String> {
    let meta = librqbit::torrent_from_bytes(bytes).map_err(|e| e.to_string())?;
    let info = meta.info.data.validate().map_err(|e| e.to_string())?;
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
    /// One-shot overwrite flags set via `set_import_overwrite`, consumed by
    /// the next `add_torrent` for that infohash.
    pending_overwrite: Arc<Mutex<HashSet<String>>>,
    /// Torrent bytes learned from a list-only resolve, keyed by infohash.
    /// Lets a magnet add start from metadata instead of waiting on the DHT
    /// while the engine lock is held.
    resolved: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    trackers: Arc<Mutex<Vec<String>>>,
    default_output: Arc<PathBuf>,
}

impl PeerSession {
    pub fn new(default_output_folder: PathBuf) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let session = rt
            .block_on(librqbit::Session::new(default_output_folder.clone()))
            .map_err(|e| e.to_string())?;
        Ok(Self::wrap(rt, session, default_output_folder))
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
            pending_overwrite: Arc::new(Mutex::new(HashSet::new())),
            resolved: Arc::new(Mutex::new(HashMap::new())),
            trackers: Arc::new(Mutex::new(Vec::new())),
            default_output: Arc::new(default_output),
        }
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
    ) -> Result<Option<Arc<librqbit::ManagedTorrent>>, EngineError> {
        let backend_err = |e| EngineError::Backend(format!("add {infohash}: {e:#}"));
        let limit = guard(&self.limits)
            .get(infohash)
            .copied()
            .map(|l| l as usize);
        let trackers = guard(&self.trackers).clone();
        let spec = guard(&self.pending_specs).remove(infohash);
        let (output_folder, only_files, file_priorities) = match spec {
            Some(spec) => {
                let base = if spec.output_dir.trim().is_empty() {
                    self.default_output.as_path().to_path_buf()
                } else {
                    PathBuf::from(spec.output_dir)
                };
                let folder = if spec.folder.is_empty() {
                    infohash.to_owned()
                } else {
                    spec.folder
                };
                (
                    Some(base.join(folder).to_string_lossy().into_owned()),
                    spec.only_files,
                    spec.file_priorities,
                )
            }
            None => (guard(&self.pending_dirs).remove(infohash), None, None),
        };
        // A magnet is only added once its metadata is known: librqbit's
        // add_torrent waits for metadata without a timeout, and that wait
        // must never happen while the engine lock is held.
        // Imports reuse the files qBittorrent already downloaded: an
        // earlier `set_import_overwrite` upgrades this add to overwrite.
        let overwrite = overwrite || guard(&self.pending_overwrite).remove(infohash);
        // A magnet is only added once its metadata is known: librqbit's
        // add_torrent waits for metadata without a timeout, and that wait
        // must never happen while the engine lock is held.
        let add = match source {
            Source::Magnet { .. } => {
                let Some(bytes) = guard(&self.resolved).get(infohash).cloned() else {
                    return Err(EngineError::NotReady(infohash.to_owned()));
                };
                librqbit::AddTorrent::from_bytes(bytes::Bytes::from(bytes))
            }
            Source::TorrentBytes { bytes } => {
                librqbit::AddTorrent::from_bytes(bytes::Bytes::from(bytes.clone()))
            }
        };
        let opts = librqbit::AddTorrentOptions {
            peer_limit: limit,
            overwrite,
            output_folder,
            only_files,
            file_priorities,
            trackers: if trackers.is_empty() {
                None
            } else {
                Some(trackers)
            },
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
                return Err(EngineError::Backend(format!("add {infohash}: timed out")));
            }
            Ok(res) => res.map_err(backend_err)?,
        };
        match resp.into_handle() {
            Some(handle) => Ok(Some(handle)),
            None => Err(EngineError::Backend(format!(
                "session returned no handle for {infohash}"
            ))),
        }
    }
}

impl crate::engine::RememberSource for PeerSession {
    fn remember_torrent_bytes(&self, infohash: &str, bytes: Vec<u8>) {
        self.remember_source(infohash, Source::TorrentBytes { bytes });
    }
}

impl Backend for PeerSession {
    type Handle = Option<Arc<librqbit::ManagedTorrent>>;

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

    /// Global speed caps in KiB/s; 0 means unlimited. Applies immediately
    /// to in-flight torrents, not just new adds.
    fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        use std::num::NonZeroU32;
        self.session
            .ratelimits
            .set_download_bps(NonZeroU32::new(down_kbps.saturating_mul(1000)));
        self.session
            .ratelimits
            .set_upload_bps(NonZeroU32::new(up_kbps.saturating_mul(1000)));
    }

    fn add_torrent(&mut self, infohash: &str) -> Result<Self::Handle, EngineError> {
        let Some(source) = guard(&self.sources).get(infohash).cloned() else {
            return Err(EngineError::Backend(format!(
                "no remembered source for {infohash}"
            )));
        };
        // New adds never overwrite files that already exist on disk.
        self.add_with_source(infohash, &source, false)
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
                self.add_with_source(infohash, &source, true)
            }
            Err(_) => Err(EngineError::BadResume(infohash.to_owned())),
        }
    }

    fn pause_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError> {
        if let Some(h) = handle {
            self.block(self.session.pause(h))
                .map_err(|e| EngineError::Backend(format!("pause: {e:#}")))?;
        }
        Ok(())
    }

    fn resume_torrent(&mut self, handle: &Self::Handle) -> Result<(), EngineError> {
        if let Some(h) = handle {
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
        }
        Ok(())
    }

    fn set_peer_limit(&mut self, handle: &Self::Handle, limit: u32) {
        if let Some(h) = handle {
            guard(&self.limits).insert(h.info_hash().as_string(), limit);
        }
    }

    fn set_output_dir(&mut self, infohash: &str, dir: String) {
        guard(&self.pending_dirs).insert(infohash.to_owned(), dir);
    }

    fn stats(&self, handle: &Self::Handle) -> EngineStats {
        let Some(h) = handle else {
            return EngineStats::default();
        };
        let s = h.stats();
        let (down_speed, up_speed, peers) = match s.live {
            Some(live) => (
                live.download_speed.as_bytes(),
                live.upload_speed.as_bytes(),
                live.snapshot.peer_stats.live,
            ),
            None => (0, 0, 0),
        };
        EngineStats {
            size_bytes: s.total_bytes,
            downloaded_bytes: s.progress_bytes,
            down_speed,
            up_speed,
            peers,
        }
    }

    fn resume_data(&self, handle: &Self::Handle) -> Vec<u8> {
        match handle {
            Some(h) => {
                let id = h.info_hash().as_string();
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
                eprintln!("pixeltorrent: update_only_files failed: {e:#}");
            }
        }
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
            .map(|(addr, stats)| crate::engine::PeerRow {
                addr,
                client: stats.client_name.unwrap_or_else(|| "unknown".to_owned()),
                downloaded_bytes: stats.counters.fetched_bytes,
                uploaded_bytes: stats.counters.uploaded_bytes,
            })
            .collect();
        rows.sort_by(|a, b| a.addr.cmp(&b.addr));
        rows
    }

    fn file_progress(&self, handle: &Self::Handle) -> Vec<u64> {
        handle
            .as_ref()
            .map(|h| h.stats().file_progress)
            .unwrap_or_default()
    }

    fn session_uploaded(&self, handle: &Self::Handle) -> u64 {
        handle
            .as_ref()
            .map(|h| h.stats().uploaded_bytes)
            .unwrap_or(0)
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
                eprintln!("pixeltorrent: update_file_priorities failed: {e:#}");
            }
        }
    }

    fn resolve_files(&self, link: &str) -> Result<Vec<ListedFile>, EngineError> {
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
                guard(&self.resolved)
                    .insert(list.info_hash.as_string(), list.torrent_bytes.to_vec());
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
