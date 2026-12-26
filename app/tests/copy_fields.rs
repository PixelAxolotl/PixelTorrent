#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::copy_fields;
use pixeltorrent::engine::{Backend, Engine, EngineCaps, EngineError, TorrentStats};
use pixeltorrent::peersession::{encode_source, Source};
use pixeltorrent::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-copy-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct SourceBackend {
    sources: HashMap<String, Vec<u8>>,
}

impl Backend for SourceBackend {
    type Handle = usize;

    fn add_torrent(&mut self, _infohash: &str) -> Result<usize, EngineError> {
        Ok(0)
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
    fn source_data(&self, infohash: &str) -> Option<Vec<u8>> {
        self.sources.get(infohash).cloned()
    }
    fn file_list(&self, _handle: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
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
    fn resolve_files(
        &self,
        _link: &str,
    ) -> Result<Vec<pixeltorrent::peersession::ListedFile>, EngineError> {
        Err(EngineError::Backend("unimplemented".to_owned()))
    }
    fn peer_rows(&self, _handle: &usize) -> Vec<pixeltorrent::engine::PeerRow> {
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

fn setup() -> Engine<SourceBackend> {
    Engine::new(
        SourceBackend::default(),
        Store::open(fresh_dir()).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    )
}

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn copy_fields_uses_original_magnet_link() {
    let mut engine = setup();
    let link = format!("magnet:?xt=urn:btih:{HASH}&dn=Original&tr=udp%3A%2F%2Ftracker");
    engine.backend_mut().sources.insert(
        HASH.to_owned(),
        encode_source(&Source::Magnet { link: link.clone() }),
    );
    engine
        .add(HASH.to_owned(), "Original".to_owned(), "D:\\DL".to_owned())
        .unwrap();

    let fields = copy_fields(&engine, HASH).unwrap();
    assert_eq!(fields.name, "Original");
    assert_eq!(fields.info_hash, HASH);
    assert_eq!(fields.magnet, link);
    assert_eq!(
        fields.content_path,
        engine.content_dir(HASH).to_string_lossy()
    );
    assert!(fields.content_path.starts_with("D:\\DL"));
    assert!(fields.content_path.contains("Original"));
}

#[test]
fn copy_fields_synthesizes_magnet_for_torrent_bytes_and_encodes_name() {
    let mut engine = setup();
    let name = "My Show [1080p] & 日本語.mkv";
    engine.backend_mut().sources.insert(
        HASH.to_owned(),
        encode_source(&Source::TorrentBytes {
            bytes: vec![1, 2, 3],
        }),
    );
    engine
        .add(HASH.to_owned(), name.to_owned(), "D:\\DL".to_owned())
        .unwrap();

    let fields = copy_fields(&engine, HASH).unwrap();
    assert_eq!(fields.name, name);
    assert_eq!(fields.info_hash, HASH);
    assert_eq!(
        fields.magnet,
        format!(
            "magnet:?xt=urn:btih:{HASH}&dn=My%20Show%20%5B1080p%5D%20%26%20%E6%97%A5%E6%9C%AC%E8%AA%9E.mkv"
        )
    );
}

#[test]
fn copy_fields_synthesizes_magnet_when_no_source_is_stored() {
    let mut engine = setup();
    engine
        .add(HASH.to_owned(), "NoSource".to_owned(), "D:\\DL".to_owned())
        .unwrap();

    let fields = copy_fields(&engine, HASH).unwrap();
    assert_eq!(
        fields.magnet,
        format!("magnet:?xt=urn:btih:{HASH}&dn=NoSource")
    );
}

#[test]
fn copy_fields_falls_back_for_corrupt_or_empty_source() {
    let mut engine = setup();
    engine
        .backend_mut()
        .sources
        .insert(HASH.to_owned(), b"not json".to_vec());
    engine
        .add(HASH.to_owned(), "Corrupt".to_owned(), "D:\\DL".to_owned())
        .unwrap();
    assert_eq!(
        copy_fields(&engine, HASH).unwrap().magnet,
        format!("magnet:?xt=urn:btih:{HASH}&dn=Corrupt")
    );

    let other = "1123456789abcdef0123456789abcdef01234567";
    engine.backend_mut().sources.insert(
        other.to_owned(),
        encode_source(&Source::Magnet {
            link: String::new(),
        }),
    );
    engine
        .add(other.to_owned(), String::new(), "D:\\DL".to_owned())
        .unwrap();
    assert_eq!(
        copy_fields(&engine, other).unwrap().magnet,
        format!("magnet:?xt=urn:btih:{other}")
    );
}

#[test]
fn copy_fields_missing_job_is_not_found() {
    let engine = setup();
    let err = copy_fields(&engine, HASH).unwrap_err();
    assert_eq!(err.code, "not_found");
}

#[test]
fn a_torrent_file_can_be_saved_once_its_metadata_is_known() {
    use pixeltorrent::commands::torrent_file;
    let mut engine = setup();
    let bytes = vec![1, 2, 3];
    let magnet = format!("magnet:?xt=urn:btih:{HASH}");
    engine.backend_mut().sources.insert(
        HASH.to_owned(),
        encode_source(&Source::Magnet { link: magnet }),
    );
    engine
        .add(
            HASH.to_owned(),
            "Show: 1/2?".to_owned(),
            "D:\\DL".to_owned(),
        )
        .unwrap();
    assert_eq!(torrent_file(&engine, HASH).unwrap_err().code, "not_ready");
    assert!(torrent_file(&engine, "nope").is_err());

    engine.backend_mut().sources.insert(
        HASH.to_owned(),
        encode_source(&Source::TorrentBytes {
            bytes: bytes.clone(),
        }),
    );
    let saved = torrent_file(&engine, HASH).unwrap();
    assert_eq!(saved, ("Show_ 1_2_.torrent".to_owned(), bytes));
}
