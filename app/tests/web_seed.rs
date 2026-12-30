//! Web seeds: a torrent whose only source is a local HTTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pixeltorrent::create::{append_url_list, read_url_list};
use pixeltorrent::engine::{AddOptions, AddSpec, Backend, Engine, EngineCaps};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::store::Store;

#[test]
fn url_list_reads_a_string_or_a_list() {
    assert_eq!(
        read_url_list(b"d8:url-list13:http://a/b/c/e"),
        vec!["http://a/b/c/".to_owned()]
    );
    assert_eq!(
        read_url_list(b"d4:infod4:name1:xe8:url-listl9:http://a/9:http://b/ee"),
        vec!["http://a/".to_owned(), "http://b/".to_owned()]
    );
    // Not http(s), nested junk before the key, and garbage all yield nothing.
    assert!(read_url_list(b"d8:url-list10:ftp://x/yyze").is_empty());
    assert!(read_url_list(b"d4:infod1:ai1ee3:fooli1ei2eee").is_empty());
    assert!(read_url_list(b"not bencode").is_empty());
    assert!(read_url_list(b"d8:url-listl").is_empty());
}

#[test]
fn append_then_read_round_trips() {
    let bytes = append_url_list(b"d4:infod1:ai1eee".to_vec(), &["http://h/x/".to_owned()]);
    assert_eq!(read_url_list(&bytes), vec!["http://h/x/".to_owned()]);
}

struct Server {
    port: u16,
    ranges: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

/// Serves files under `root` with `Range` support, one thread per request.
fn serve(root: PathBuf) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ranges = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (r2, s2) = (ranges.clone(), stop.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            if s2.load(Ordering::Relaxed) {
                break;
            }
            let Ok(mut conn) = conn else { continue };
            let root = root.clone();
            let r2 = r2.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let Ok(n) = conn.read(&mut buf) else { return };
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .replace("%20", " ");
                let range = req.lines().find_map(|l| {
                    let l = l.to_lowercase();
                    let v = l.strip_prefix("range: bytes=")?.to_owned();
                    let (a, b) = v.split_once('-')?;
                    Some((a.parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?))
                });
                let Ok(data) = std::fs::read(root.join(&path)) else {
                    let _ = conn.write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                    return;
                };
                let (status, body) = match range {
                    Some((a, b)) if b < data.len() => {
                        r2.fetch_add(1, Ordering::Relaxed);
                        ("206 Partial Content", data[a..=b].to_vec())
                    }
                    _ => ("200 OK", data),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let _ = conn.write_all(&body);
            });
        }
    });
    Server { port, ranges, stop }
}

fn make_torrent(show: &Path, web_seed: &str) -> (Vec<u8>, String) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let made = rt
        .block_on(async {
            librqbit::create_torrent(
                show,
                librqbit::CreateTorrentOptions {
                    name: Some("Show"),
                    trackers: vec![],
                    piece_length: Some(16384),
                    ..Default::default()
                },
                &librqbit::spawn_utils::BlockingSpawner::new(2),
            )
            .await
        })
        .unwrap();
    let bytes = append_url_list(made.as_bytes().unwrap().to_vec(), &[web_seed.to_owned()]);
    let hash = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    (bytes, hash)
}

#[test]
fn torrent_downloads_from_a_web_seed_alone() {
    let base = std::env::temp_dir().join(format!("pixeltorrent-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let host = base.join("host");
    let show = host.join("Show");
    std::fs::create_dir_all(show.join("sub")).unwrap();
    let a: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let b: Vec<u8> = (0..70_001u32).map(|i| (i % 13) as u8).collect();
    std::fs::write(show.join("a.bin"), &a).unwrap();
    std::fs::write(show.join("sub").join("b.bin"), &b).unwrap();

    let server = serve(host.clone());
    let (torrent, hash) = make_torrent(&show, &format!("http://127.0.0.1:{}/", server.port));

    let out = base.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let config = SessionConfig {
        enable_incoming: false,
        upnp: false,
        natpmp: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        ..SessionConfig::default()
    };
    let mut backend = PeerSession::new_with_config(out.clone(), config).unwrap();
    backend.set_web_seeds(true);
    backend.remember_source(&hash, Source::TorrentBytes { bytes: torrent });
    backend.configure_add(
        &hash,
        &AddSpec {
            output_dir: out.to_string_lossy().into_owned(),
            folder: "Show".to_owned(),
            only_files: None,
            file_priorities: None,
            sequential: None,
        },
    );
    let handle = backend.add_torrent(&hash).unwrap().expect("handle");

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let s = handle.stats();
        if s.finished {
            break;
        }
        assert!(Instant::now() < deadline, "web seed download stalled: {s}");
        std::thread::sleep(Duration::from_millis(100));
    }
    server.stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", server.port));

    assert_eq!(std::fs::read(out.join("Show").join("a.bin")).unwrap(), a);
    assert_eq!(
        std::fs::read(out.join("Show").join("sub").join("b.bin")).unwrap(),
        b
    );
    assert!(
        server.ranges.load(Ordering::Relaxed) > 0,
        "no range requests were made"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The "Choose files" window saves an order of the ticked files only.
#[test]
fn a_file_ticked_again_after_choosing_files_is_downloaded() {
    let base = std::env::temp_dir().join(format!("pixeltorrent-ws-tick-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let show = base.join("host").join("Show");
    std::fs::create_dir_all(&show).unwrap();
    let file = |len: u32, step: u32| (0..len).map(|i| (i % step) as u8).collect::<Vec<u8>>();
    std::fs::write(show.join("a.bin"), file(100_000, 251)).unwrap();
    std::fs::write(show.join("b.bin"), file(70_001, 13)).unwrap();
    let server = serve(base.join("host"));
    let (torrent, hash) = make_torrent(&show, &format!("http://127.0.0.1:{}/", server.port));

    let out = base.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let config = SessionConfig {
        enable_incoming: false,
        upnp: false,
        natpmp: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        ..SessionConfig::default()
    };
    let backend = PeerSession::new_with_config(out.clone(), config).unwrap();
    backend.set_web_seeds(true);
    backend.remember_source(&hash, Source::TorrentBytes { bytes: torrent });
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    let mut engine = Engine::new(backend, Store::open(base.join("data")).unwrap(), caps);
    let first_only = AddOptions {
        only_files: Some([0].into_iter().collect()),
        ..Default::default()
    };
    let to = out.to_string_lossy().into_owned();
    engine
        .add_with_options(hash.clone(), "Show".into(), to, first_only)
        .unwrap();
    let arrives = |engine: &mut Engine<PeerSession>, index: usize| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            engine.tick_elapsed(1);
            let files = engine.file_details(&hash).unwrap();
            if files.get(index).is_some_and(|f| f.progress >= 1.0) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    };
    assert!(arrives(&mut engine, 0), "the first file did not download");
    engine.set_file_priorities(&hash, vec![0]).unwrap();
    engine.set_file_enabled(&hash, 1, true).unwrap();
    let second = arrives(&mut engine, 1);
    server.stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(("127.0.0.1", server.port));
    assert!(second, "the file ticked later was never asked for");
    drop(engine);
    let _ = std::fs::remove_dir_all(&base);
}
