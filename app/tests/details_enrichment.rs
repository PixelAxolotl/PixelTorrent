#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::{
    content_dir, Backend, Engine, EngineCaps, EngineError, PeerRow, TrackerRow,
};
use pixeltorrent::peersession::{
    magnet_trackers, merge_tracker_urls, peer_flags, peer_port, torrent_trackers, tracker_protocol,
};
use pixeltorrent::store::Store;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(900);

fn fresh_dir() -> std::path::PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pixeltorrent-de-test-{n}-{}", std::process::id()));
    temp::prepare(&dir);
    dir
}

#[derive(Default)]
struct EnrichFake {
    trackers: Vec<TrackerRow>,
}

impl Backend for EnrichFake {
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
    fn source_data(&self, _infohash: &str) -> Option<Vec<u8>> {
        None
    }
    fn file_list(&self, _handle: &usize) -> Option<Vec<pixeltorrent::peersession::ListedFile>> {
        None
    }
    fn current_only(&self, _handle: &usize) -> Option<Vec<usize>> {
        None
    }
    fn set_only_files(&mut self, _handle: &usize, _only: &std::collections::HashSet<usize>) {}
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
    fn peer_rows(&self, _handle: &usize) -> Vec<PeerRow> {
        Vec::new()
    }
    fn tracker_rows(&self, _handle: &usize, _infohash: &str) -> Vec<TrackerRow> {
        self.trackers.clone()
    }
    fn file_progress(&self, _handle: &usize) -> Vec<u64> {
        Vec::new()
    }
    fn session_uploaded(&self, _handle: &usize) -> u64 {
        0
    }
    fn stats(&self, _handle: &usize) -> pixeltorrent::engine::TorrentStats {
        pixeltorrent::engine::TorrentStats::default()
    }
    fn resume_data(&self, _handle: &usize) -> Vec<u8> {
        br#"{"t":1}"#.to_vec()
    }
}

#[test]
fn content_dir_joins_folder() {
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(content_dir("/dl", "Show.S01"), format!("/dl{sep}Show.S01"));
}

#[test]
fn content_dir_flat_layouts() {
    assert_eq!(content_dir("/dl", "."), "/dl");
    assert_eq!(content_dir("/dl", ""), "/dl");
    assert_eq!(content_dir("", "Show.S01"), "Show.S01");
}

#[test]
fn peer_port_parses_v4_v6_and_garbage() {
    assert_eq!(peer_port("1.2.3.4:6881"), 6881);
    assert_eq!(peer_port("[2001:db8::1]:51413"), 51413);
    assert_eq!(peer_port("not-an-addr"), 0);
    assert_eq!(peer_port("1.2.3.4:notaport"), 0);
}

#[test]
fn peer_flags_compact_letters() {
    assert_eq!(peer_flags(0, 0, 0), "—");
    assert_eq!(peer_flags(5, 0, 0), "U");
    assert_eq!(peer_flags(0, 7, 0), "D");
    assert_eq!(peer_flags(1, 2, 3), "U D I");
}

#[test]
fn tracker_protocol_labels() {
    assert_eq!(tracker_protocol("http://t.example/a"), "HTTP");
    assert_eq!(tracker_protocol("https://t.example/a"), "HTTPS");
    assert_eq!(tracker_protocol("udp://t.example:80/a"), "UDP");
    assert_eq!(tracker_protocol("ws://t.example/a"), "WS");
    assert_eq!(tracker_protocol("wss://t.example/a"), "WSS");
    assert_eq!(tracker_protocol("bogus"), "—");
}

#[test]
fn magnet_trackers_decoded() {
    let link = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\
        &tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce\
        &tr=https://other.example/announce";
    assert_eq!(
        magnet_trackers(link),
        vec![
            "udp://tracker.example:1337/announce".to_owned(),
            "https://other.example/announce".to_owned(),
        ]
    );
    assert!(magnet_trackers("not a magnet").is_empty());
}

#[test]
fn torrent_trackers_rejects_garbage() {
    assert!(torrent_trackers(b"definitely not a torrent").is_empty());
}

#[test]
fn merge_tracker_urls_dedupes_and_tiers() {
    let merged = merge_tracker_urls(
        vec![
            "udp://a.example/x".to_owned(),
            "udp://a.example/x".to_owned(),
        ],
        vec![
            "udp://a.example/x".to_owned(),
            "https://b.example/y".to_owned(),
        ],
    );
    assert_eq!(
        merged,
        vec![
            ("udp://a.example/x".to_owned(), 0),
            ("https://b.example/y".to_owned(), 1),
        ]
    );
}

#[test]
fn engine_details_carries_trackers_and_content_dir() {
    let mut engine = Engine::new(
        EnrichFake {
            trackers: vec![TrackerRow {
                url: "udp://a.example/x".to_owned(),
                tier: 0,
                protocol: "UDP".to_owned(),
                status: "Stopped".to_owned(),
                peers: None,
                seeds: None,
                leeches: None,
                downloaded: None,
                message: "Configured tracker".to_owned(),
                next_announce: None,
            }],
        },
        Store::open(fresh_dir()).unwrap(),
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("aa".into(), "job".to_owned(), "/tmp/dl".to_owned())
        .unwrap();
    let d = engine.details("aa").unwrap();
    assert_eq!(d.save_dir, "/tmp/dl");
    assert_eq!(
        d.content_dir,
        content_dir(
            "/tmp/dl",
            &pixeltorrent::engine::data_folder_name("job", "aa")
        )
    );
    assert_eq!(d.trackers.len(), 1);
    assert_eq!(d.trackers[0].protocol, "UDP");
}
