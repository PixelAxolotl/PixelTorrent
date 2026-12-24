#![allow(dead_code)]

mod location;
#[allow(unused_imports)]
pub use location::set_location;

use pixeltorrent::create::{create, CreateInput};
use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, PeerRow, PieceBitfield, TorrentStats,
};
use pixeltorrent::guarded_storage::{Expect, FileId};
use pixeltorrent::peersession::{encode_source, ListedFile, Source};
use pixeltorrent::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pt-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u8).wrapping_mul(31).wrapping_add(seed)) ^ (i >> 8) as u8)
        .collect()
}

pub fn make_torrent(content: &Path) -> Vec<u8> {
    let made = create(&CreateInput {
        source: content.to_string_lossy().into_owned(),
        piece: "16 KiB".into(),
        ..Default::default()
    })
    .unwrap();
    std::fs::read(&made.path).unwrap()
}

/// In-memory backend that records calls and can store a torrent's metadata.
#[derive(Default)]
pub struct Fake {
    pub next: usize,
    pub added: Vec<usize>,
    pub removed: Vec<usize>,
    pub paused: Vec<usize>,
    pub resumed: Vec<usize>,
    pub specs: Vec<(String, AddSpec)>,
    pub overwrite: Vec<(String, bool)>,
    pub output_dirs: Vec<(String, String)>,
    pub only_sets: Vec<(usize, Vec<usize>)>,
    pub priority_sets: Vec<(usize, Vec<usize>)>,
    pub only_by_handle: HashMap<usize, Vec<usize>>,
    pub priorities_by_handle: HashMap<usize, Vec<usize>>,
    pub files: Vec<ListedFile>,
    pub stats: TorrentStats,
    pub torrent: Arc<Mutex<Option<Vec<u8>>>>,
    /// Like the real backend for a job restored without a handle.
    pub no_source: bool,
    pub fail_add: bool,
    /// Per file; empty like librqbit's after a failed check.
    pub progress: Vec<u64>,
    pub differing: Vec<(usize, u64)>,
    pub have: Vec<bool>,
}

impl Fake {
    pub fn with_torrent(torrent: Arc<Mutex<Option<Vec<u8>>>>, files: Vec<(&str, u64)>) -> Self {
        Self {
            torrent,
            files: files
                .into_iter()
                .enumerate()
                .map(|(index, (path, len))| ListedFile {
                    index,
                    path: path.to_owned(),
                    len,
                })
                .collect(),
            ..Default::default()
        }
    }
}

impl Backend for Fake {
    type Handle = usize;

    fn configure_add(&mut self, id: &str, spec: &AddSpec) {
        self.specs.push((id.to_owned(), spec.clone()));
    }

    fn set_import_overwrite(&mut self, id: &str, overwrite: bool) {
        self.overwrite.push((id.to_owned(), overwrite));
    }

    fn add_torrent(&mut self, _id: &str) -> Result<usize, EngineError> {
        if self.fail_add {
            return Err(EngineError::Backend("add refused".into()));
        }
        self.next += 1;
        self.added.push(self.next);
        Ok(self.next)
    }

    fn restore_torrent(&mut self, id: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(id)
    }

    fn add_guarded(
        &mut self,
        id: &str,
        _root: &Path,
        _root_id: FileId,
        _plan: Vec<Expect>,
    ) -> Result<usize, EngineError> {
        self.add_torrent(id)
    }

    fn differing(&self, _id: &str) -> Vec<(usize, u64)> {
        self.differing.clone()
    }

    fn have_pieces(&self, _handle: &usize) -> Option<PieceBitfield> {
        Some(PieceBitfield {
            have: self.have.clone(),
            piece_length: 16384,
        })
    }

    fn pause_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.paused.push(*handle);
        Ok(())
    }

    fn resume_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.resumed.push(*handle);
        Ok(())
    }

    fn remove_torrent(&mut self, handle: &usize) -> Result<(), EngineError> {
        self.removed.push(*handle);
        Ok(())
    }

    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}

    fn set_output_dir(&mut self, id: &str, dir: String) {
        self.output_dirs.push((id.to_owned(), dir));
    }

    fn source_data(&self, _id: &str) -> Option<Vec<u8>> {
        if self.no_source {
            return None;
        }
        let torrent = self.torrent.lock().unwrap().clone();
        match torrent {
            Some(bytes) => Some(encode_source(&Source::TorrentBytes { bytes })),
            None => Some(br#"{"Magnet":{"link":"magnet:?xt=urn:btih:aa"}}"#.to_vec()),
        }
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        Some(self.files.clone())
    }

    fn current_only(&self, handle: &usize) -> Option<Vec<usize>> {
        self.only_by_handle.get(handle).cloned()
    }

    fn set_only_files(&mut self, handle: &usize, only: &HashSet<usize>) {
        let mut sorted: Vec<usize> = only.iter().copied().collect();
        sorted.sort_unstable();
        self.only_sets.push((*handle, sorted.clone()));
        self.only_by_handle.insert(*handle, sorted);
    }

    fn current_priorities(&self, handle: &usize) -> Option<Vec<usize>> {
        self.priorities_by_handle.get(handle).cloned()
    }

    fn set_file_priorities(&mut self, handle: &usize, order: &[usize]) {
        self.priority_sets.push((*handle, order.to_vec()));
        self.priorities_by_handle.insert(*handle, order.to_vec());
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        self.progress.clone()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("n/a".into()))
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        self.stats.clone()
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

pub fn engine_with(dir: &Path, backend: Fake, max_active: u32) -> Engine<Fake> {
    Engine::new(
        backend,
        Store::open(dir).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active,
        },
    )
}
