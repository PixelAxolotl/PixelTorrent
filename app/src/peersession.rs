use crate::engine::{Backend, EngineError, TorrentStats as EngineStats};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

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

pub struct PeerSession {
    rt: tokio::runtime::Runtime,
    session: std::sync::Arc<librqbit::Session>,
    sources: Mutex<HashMap<String, Source>>,
    limits: Mutex<HashMap<String, u32>>,
    pending_dirs: Mutex<HashMap<String, String>>,
    trackers: Mutex<Vec<String>>,
}

impl PeerSession {
    pub fn new(default_output_folder: PathBuf) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let session = rt
            .block_on(librqbit::Session::new(default_output_folder))
            .map_err(|e| e.to_string())?;
        Ok(Self::wrap(rt, session))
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
                default_output_folder,
                opts,
            ))
            .map_err(|e| e.to_string())?;
        Ok(Self::wrap(rt, session))
    }

    fn wrap(rt: tokio::runtime::Runtime, session: std::sync::Arc<librqbit::Session>) -> Self {
        Self {
            rt,
            session,
            sources: Mutex::new(HashMap::new()),
            limits: Mutex::new(HashMap::new()),
            pending_dirs: Mutex::new(HashMap::new()),
            trackers: Mutex::new(Vec::new()),
        }
    }

    /// Extra trackers merged into every added torrent (refreshed daily from
    /// the trackerslist URL). Applies to new adds and restarts; live
    /// torrents keep the list they started with.
    pub fn set_trackers(&self, list: Vec<String>) {
        *guard(&self.trackers) = list;
    }

    /// Global speed caps in KiB/s; 0 means unlimited. Applies immediately
    /// to in-flight torrents, not just new adds.
    pub fn apply_caps(&self, down_kbps: u32, up_kbps: u32) {
        use std::num::NonZeroU32;
        self.session
            .ratelimits
            .set_download_bps(NonZeroU32::new(down_kbps.saturating_mul(1000)));
        self.session
            .ratelimits
            .set_upload_bps(NonZeroU32::new(up_kbps.saturating_mul(1000)));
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
    ) -> Result<Option<std::sync::Arc<librqbit::ManagedTorrent>>, EngineError> {
        let backend_err = |e| EngineError::Backend(format!("add {infohash}: {e:#}"));
        let limit = guard(&self.limits)
            .get(infohash)
            .copied()
            .map(|l| l as usize);
        let output_folder = guard(&self.pending_dirs).remove(infohash);
        let trackers = guard(&self.trackers).clone();
        let opts = librqbit::AddTorrentOptions {
            peer_limit: limit,
            overwrite: true,
            output_folder,
            trackers: if trackers.is_empty() {
                None
            } else {
                Some(trackers)
            },
            ..Default::default()
        };
        let add = match source {
            Source::Magnet { link } => librqbit::AddTorrent::from_url(link.clone()),
            Source::TorrentBytes { bytes } => {
                librqbit::AddTorrent::from_bytes(bytes::Bytes::from(bytes.clone()))
            }
        };
        let resp = self
            .block(self.session.add_torrent(add, Some(opts)))
            .map_err(backend_err)?;
        match resp.into_handle() {
            Some(handle) => Ok(Some(handle)),
            None => Err(EngineError::Backend(format!(
                "session returned no handle for {infohash}"
            ))),
        }
    }
}

impl Backend for PeerSession {
    type Handle = Option<std::sync::Arc<librqbit::ManagedTorrent>>;

    fn add_torrent(&mut self, infohash: &str) -> Result<Self::Handle, EngineError> {
        let Some(source) = guard(&self.sources).get(infohash).cloned() else {
            return Err(EngineError::Backend(format!(
                "no remembered source for {infohash}"
            )));
        };
        self.add_with_source(infohash, &source)
    }

    fn restore_torrent(
        &mut self,
        infohash: &str,
        resume: &[u8],
    ) -> Result<Self::Handle, EngineError> {
        match decode_source(resume) {
            Ok(source) => {
                guard(&self.sources).insert(infohash.to_owned(), source.clone());
                self.add_with_source(infohash, &source)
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
        let resp = self
            .block(self.session.add_torrent(add, Some(opts)))
            .map_err(|e| EngineError::Backend(format!("resolve magnet: {e:#}")))?;
        match resp {
            librqbit::AddTorrentResponse::ListOnly(list) => Ok(list
                .info
                .iter_file_details()
                .enumerate()
                .map(|(index, fd)| ListedFile {
                    index,
                    path: fd.filename.to_pathbuf().to_string_lossy().into_owned(),
                    len: fd.len,
                })
                .collect()),
            _ => Err(EngineError::Backend(
                "expected list-only response".to_owned(),
            )),
        }
    }
}
