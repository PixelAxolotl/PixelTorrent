use pixeltorrent::engine::{
    AddSpec, Backend, Engine, EngineCaps, EngineError, JobState, PeerRow, TorrentStats,
};
use pixeltorrent::peersession::{ListedFile, PeerSession, Source};
use pixeltorrent::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn fresh_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("pixeltorrent-adopt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Single-file torrent `x.txt` holding the 3-byte piece `abc` (SHA1 known).
fn torrent_abc() -> (Vec<u8>, String) {
    let hash: [u8; 20] = [
        0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50, 0xc2,
        0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
    ];
    let mut bytes =
        b"d8:announce0:4:infod6:lengthi3e4:name5:x.txt12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&hash);
    bytes.extend_from_slice(b"ee");
    let id = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    (bytes, id)
}

fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn add_spec(output_dir: &Path) -> AddSpec {
    AddSpec {
        output_dir: output_dir.to_string_lossy().into_owned(),
        folder: String::new(),
        only_files: None,
        file_priorities: None,
        sequential: None,
    }
}

#[test]
fn peer_session_adopts_existing_complete_files() {
    let base = fresh_dir("complete");
    let save = base.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("x.txt"), b"abc").unwrap();
    let (bytes, id) = torrent_abc();
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    backend.configure_add(&id, &add_spec(&save));
    let handle = backend.add_torrent(&id).unwrap().expect("handle");
    let mut last = String::new();
    let stats = wait_until(|| {
        let s = handle.stats();
        assert!(s.error.is_none(), "add error: {:?}", s.error);
        last = format!("{s}");
        s.finished
    });
    assert!(stats, "existing data was not adopted to finished: {last}");
    assert_eq!(std::fs::read(save.join("x.txt")).unwrap(), b"abc");
}

#[test]
fn peer_session_adopts_partial_files_and_creates_missing() {
    let base = fresh_dir("partial");
    let save = base.join("save");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("a.txt"), b"abc").unwrap();
    let mut bytes = b"d8:announce0:4:infod5:filesld6:lengthi3e4:pathl5:a.txteed6:lengthi3e4:pathl5:b.txteee4:name4:Show12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
    let id = meta.info_hash.as_string();
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    backend.configure_add(&id, &add_spec(&save));
    let handle = backend.add_torrent(&id).unwrap().expect("handle");
    assert!(
        wait_until(|| {
            let s = handle.stats();
            assert!(s.error.is_none(), "add error: {:?}", s.error);
            s.progress_bytes == 0 && b_path_ready(&save)
        }),
        "missing file was not created"
    );
    assert_eq!(std::fs::read(save.join("a.txt")).unwrap(), b"abc");
    let b_len = std::fs::metadata(save.join("b.txt"))
        .map(|m| m.len())
        .unwrap_or(0);
    assert!(b_len <= 3, "unexpected size for b.txt: {b_len}");
}

fn b_path_ready(save: &Path) -> bool {
    save.join("b.txt").exists()
}

#[test]
fn engine_normal_add_over_existing_files_is_not_error() {
    let base = fresh_dir("engine");
    let save = base.join("save");
    std::fs::create_dir_all(save.join("Show")).unwrap();
    std::fs::write(save.join("Show").join("x.txt"), b"abc").unwrap();
    let (bytes, id) = torrent_abc();
    let session = base.join("session");
    let backend = PeerSession::new_ephemeral(session.clone()).unwrap();
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    let caps = EngineCaps {
        per_torrent: 10,
        total: 100,
        max_active: 5,
    };
    let mut engine = Engine::new(backend, Store::open(base.join("store")).unwrap(), caps);
    engine
        .add(
            id.clone(),
            "Show".to_owned(),
            save.to_string_lossy().into_owned(),
        )
        .unwrap();
    engine.tick();
    let job = engine.jobs().into_iter().find(|j| j.id == id).unwrap();
    assert_ne!(job.state, JobState::Error, "error: {:?}", job.error);
}

#[derive(Default)]
struct SpecBackend {
    folders: HashMap<String, String>,
    next: usize,
}

impl Backend for SpecBackend {
    type Handle = usize;

    fn configure_add(&mut self, infohash: &str, spec: &AddSpec) {
        self.folders
            .insert(infohash.to_owned(), spec.folder.clone());
    }

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        let handle = self.next;
        self.next += 1;
        Ok(handle)
    }

    fn restore_torrent(&mut self, infohash: &str, _resume: &[u8]) -> Result<usize, EngineError> {
        self.add_torrent(infohash)
    }

    fn pause_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn resume_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn remove_torrent(&mut self, _handle: &usize) -> Result<(), EngineError> {
        Ok(())
    }

    fn set_peer_limit(&mut self, _handle: &usize, _limit: u32) {}

    fn set_output_dir(&mut self, _infohash: &str, _dir: String) {}

    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }

    fn file_list(&self, _handle: &usize) -> Option<Vec<ListedFile>> {
        None
    }

    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_only_files(&mut self, _handle: &usize, _only: &HashSet<usize>) {}

    fn current_priorities(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }

    fn set_file_priorities(&mut self, _handle: &usize, _order: &[usize]) {}

    fn resolve_files(&self, _link: &str) -> Result<Vec<ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }

    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }

    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }

    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }

    fn stats(&self, _handle: &usize) -> TorrentStats {
        TorrentStats::default()
    }

    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

#[test]
fn colliding_job_folders_get_infohash_suffix() {
    let dir = fresh_dir("collision");
    let caps = EngineCaps {
        per_torrent: 10,
        total: 100,
        max_active: 5,
    };
    let mut engine = Engine::new(
        SpecBackend::default(),
        Store::open(dir.join("store")).unwrap(),
        caps,
    );
    engine
        .add("aa".into(), "Show".to_owned(), String::new())
        .unwrap();
    engine
        .add("bb".into(), "Show".to_owned(), String::new())
        .unwrap();
    engine.tick();
    let folders = &engine.backend().folders;
    assert_eq!(folders["aa"], "Show");
    assert_eq!(folders["bb"], "Show [bb]");
}
