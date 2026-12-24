//! BitTorrent v2 and hybrid torrents (BEP 52). The `.torrent` fixtures are the
//! engine's libtorrent-made ones; their file contents are generated here.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pixeltorrent::commands::{add_magnet, check_magnet_new, copy_fields};
use pixeltorrent::engine::{AddSpec, Backend, Engine, EngineCaps};
use pixeltorrent::peersession::{PeerSession, SessionConfig, Source};
use pixeltorrent::reattach::{classify, Action};
use pixeltorrent::store::{ContentLayout, Store};
use pixeltorrent::verification::{verify_torrent, FileOutcome};

#[path = "common/temp.rs"]
mod temp;

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../third-party/rqbit/crates/librqbit_core/src/resources/test/bep52/",
            $name,
            ".torrent"
        ))
        .as_slice()
    };
}

const V2_MULTI: &[u8] = fixture!("v2_multi");
const HYBRID_MULTI: &[u8] = fixture!("hybrid_multi");
const V2_SINGLE: &[u8] = fixture!("v2_single");

const MULTI_FILES: [(&str, usize); 7] = [
    ("a/small.bin", 5_000),
    ("a/three_blocks.bin", 40_000),
    ("a/exact.bin", 131_072),
    ("a/b/c/nested.bin", 300_000),
    ("empty.txt", 0),
    ("ünïcødé/日本語.bin", 70_000),
    ("z_big.bin", 1_100_000),
];
const SINGLE_FILE: [(&str, usize); 1] = [("single.bin", 200_000)];
const PIECES: usize = 28;

/// Same as `content()` in the fixtures' `make_fixtures.py`.
fn content(path: &str, len: usize) -> Vec<u8> {
    let mut state = path.bytes().fold(0x811C_9DC5u32, |s, b| {
        (s ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pixeltorrent-v2-{tag}-{}", std::process::id()));
    temp::prepare(&dir);
    dir
}

fn write_files(root: &Path, files: &[(&str, usize)]) {
    for (path, len) in files {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content(path, *len)).unwrap();
    }
}

fn flip_byte(path: &Path, at: usize) {
    let mut data = std::fs::read(path).unwrap();
    data[at] ^= 0xff;
    std::fs::write(path, data).unwrap();
}

/// The torrent as a magnet gets it from peers: no `piece layers`, which is the
/// last entry of the root dictionary.
fn without_layers(torrent: &[u8]) -> Vec<u8> {
    let key = b"12:piece layers";
    let at = torrent.windows(key.len()).position(|w| w == key).unwrap();
    let mut out = torrent[..at].to_vec();
    out.push(b'e');
    out
}

fn hashes(torrent: &[u8]) -> (String, String) {
    let meta = librqbit::torrent_from_bytes(torrent).unwrap();
    (
        meta.info_hash.as_string(),
        meta.info_hash_v2.unwrap().as_string(),
    )
}

fn engine(dir: &Path) -> Engine<PeerSession> {
    let backend = PeerSession::new_ephemeral(dir.join("default")).unwrap();
    let caps = EngineCaps {
        per_torrent: 50,
        total: 200,
        max_active: 5,
    };
    Engine::new(backend, Store::open(dir.join("store")).unwrap(), caps)
}

#[test]
fn a_btmh_only_magnet_is_added_under_the_truncated_hash() {
    let dir = fresh_dir("intake");
    let mut engine = engine(&dir);
    let (id, v2) = hashes(V2_MULTI);
    assert_eq!(id, v2[..40]);
    let link = format!("magnet:?xt=urn:btmh:1220{v2}&dn=Two");

    assert_eq!(check_magnet_new(&engine, &link).unwrap(), id);
    let save = dir.join("save").to_string_lossy().into_owned();
    let added = add_magnet(&mut engine, &link, &save, ContentLayout::Original).unwrap();
    assert_eq!(added, id);
    engine
        .backend()
        .remember_source(&id, Source::Magnet { link: link.clone() });
    assert_eq!(copy_fields(&engine, &id).unwrap().magnet, link);

    let short = format!("magnet:?xt=urn:btmh:1220{}", &v2[..40]);
    assert!(check_magnet_new(&engine, &short).is_err());
}

#[test]
fn v2_and_hybrid_torrents_verify() {
    for (tag, torrent, files, pieces) in [
        ("v2", V2_MULTI, &MULTI_FILES[..], PIECES),
        ("hybrid", HYBRID_MULTI, &MULTI_FILES[..], PIECES),
        ("single", V2_SINGLE, &SINGLE_FILE[..], 4),
    ] {
        let dir = fresh_dir(&format!("verify-{tag}"));
        write_files(&dir, files);
        let report = verify_torrent(torrent, &dir, None).unwrap();
        assert!(report.complete, "{tag}: {}", report.summary());
        assert_eq!(report.verified_pieces, pieces, "{tag}");
        let total: usize = report
            .files
            .iter()
            .filter(|f| f.outcome == FileOutcome::Ok)
            .map(|f| f.len as usize)
            .sum();
        assert_eq!(total, files.iter().map(|f| f.1).sum::<usize>(), "{tag}");
    }
}

#[test]
fn damage_and_a_missing_file_are_pinned_to_their_files() {
    for (tag, torrent) in [("v2", V2_MULTI), ("hybrid", HYBRID_MULTI)] {
        let dir = fresh_dir(&format!("damage-{tag}"));
        write_files(&dir, &MULTI_FILES);
        flip_byte(&dir.join("z_big.bin"), 500_000);
        std::fs::remove_file(dir.join("a/exact.bin")).unwrap();

        let report = verify_torrent(torrent, &dir, None).unwrap();
        assert_eq!(report.damaged_pieces, 1, "{tag}");
        assert_eq!(report.missing_pieces, 2, "{tag}");
        for file in &report.files {
            let expected = match file.path.replace('\\', "/").as_str() {
                "z_big.bin" => FileOutcome::Damaged,
                "a/exact.bin" => FileOutcome::Missing,
                path if path.starts_with(".pad") => FileOutcome::Skipped,
                _ => FileOutcome::Ok,
            };
            assert_eq!(file.outcome, expected, "{tag}: {}", file.path);
        }
    }
}

#[test]
fn unknown_piece_layers_are_an_error_not_damage() {
    let dir = fresh_dir("layers");
    let bare = without_layers(V2_MULTI);
    // Nothing to hash: nothing to complain about.
    let empty = verify_torrent(&bare, &dir.join("absent"), None).unwrap();
    assert_eq!(empty.damaged_pieces, 0);
    write_files(&dir, &MULTI_FILES);
    let err = verify_torrent(&bare, &dir, None).unwrap_err();
    assert!(err.contains("piece hashes"), "{err}");
}

/// As saved for a `btih` magnet: the v1 hashes are enough for its data.
#[test]
fn a_hybrid_without_piece_layers_is_checked_by_its_v1_hashes() {
    let dir = fresh_dir("layers-hybrid");
    let bare = without_layers(HYBRID_MULTI);
    write_files(&dir, &MULTI_FILES);
    assert!(verify_torrent(&bare, &dir, None).unwrap().complete);
    flip_byte(&dir.join("z_big.bin"), 1_000);
    assert_eq!(verify_torrent(&bare, &dir, None).unwrap().damaged_pieces, 1);
}

#[test]
fn locate_accepts_a_v2_folder() {
    let dir = fresh_dir("locate");
    write_files(&dir, &MULTI_FILES);
    let root = std::fs::canonicalize(&dir).unwrap();
    let found = classify(V2_MULTI, &root, None, &[], Action::Locate(&root), &root).unwrap();
    let report = verify_torrent(V2_MULTI, &root, None).unwrap();
    let lengths: Vec<u64> = report.files.iter().map(|f| f.len).collect();
    assert_eq!(found.good, lengths);
    assert!(found.unchecked.is_empty());
}

#[test]
fn the_copied_magnet_names_v2_and_hybrid_torrents_properly() {
    for (tag, torrent, has_v1) in [("v2", V2_MULTI, false), ("hybrid", HYBRID_MULTI, true)] {
        let dir = fresh_dir(&format!("copy-{tag}"));
        let mut engine = engine(&dir);
        let (id, v2) = hashes(torrent);
        engine.backend().remember_source(
            &id,
            Source::TorrentBytes {
                bytes: torrent.to_vec(),
            },
        );
        let save = dir.join("save").to_string_lossy().into_owned();
        engine.add(id.clone(), "Show".to_owned(), save).unwrap();

        let v1 = if has_v1 {
            format!("xt=urn:btih:{id}&")
        } else {
            String::new()
        };
        assert_eq!(
            copy_fields(&engine, &id).unwrap().magnet,
            format!("magnet:?{v1}xt=urn:btmh:1220{v2}&dn=Show")
        );
    }
}

/// An HTTP tracker that only ever names one local peer.
fn tracker(peer_port: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/announce",
        listener.local_addr().unwrap().port()
    );
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut request = [0u8; 4096];
            if conn.read(&mut request).is_err() {
                continue;
            }
            let mut body = b"d8:intervali1e5:peers6:\x7f\x00\x00\x01".to_vec();
            body.extend(peer_port.to_be_bytes());
            body.push(b'e');
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(head.as_bytes());
            let _ = conn.write_all(&body);
        }
    });
    url
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn add(session: &mut PeerSession, id: &str, dir: &Path) -> <PeerSession as Backend>::Handle {
    session.configure_add(
        id,
        &AddSpec {
            output_dir: dir.to_string_lossy().into_owned(),
            folder: String::new(),
            only_files: None,
            file_priorities: None,
        },
    );
    session.add_torrent(id).unwrap()
}

/// Loopback only: a seeder, a tracker naming it, and a btmh-only magnet.
fn download_from_btmh(tag: &str, torrent: &[u8]) {
    let dir = fresh_dir(tag);
    let (seed_dir, leech_dir) = (dir.join("seed"), dir.join("leech"));
    write_files(&seed_dir, &MULTI_FILES);
    std::fs::create_dir_all(&leech_dir).unwrap();
    let (v1, v2) = hashes(torrent);
    // The job's id comes from the link alone, also for a hybrid torrent.
    let id = v2[..40].to_owned();

    let config = SessionConfig {
        ipv4_only: true,
        upnp: false,
        natpmp: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        ..SessionConfig::default()
    };
    let mut seeder = PeerSession::new_with_config(seed_dir.clone(), config.clone()).unwrap();
    seeder.remember_source(
        &v1,
        Source::TorrentBytes {
            bytes: torrent.to_vec(),
        },
    );
    let seeding = add(&mut seeder, &v1, &seed_dir).expect("seeder handle");
    wait_for("seeder checked", || seeding.stats().finished);

    let url = tracker(seeder.listen_port().expect("seeder listens"));
    let link = format!("magnet:?xt=urn:btmh:1220{v2}&tr={url}");
    let config = SessionConfig {
        enable_incoming: false,
        disable_trackers: false,
        ..config
    };
    let mut leecher = PeerSession::new_with_config(leech_dir.clone(), config).unwrap();
    leecher.resolve_files(&link).unwrap();
    leecher.remember_source(&id, Source::Magnet { link });
    let before = leecher.resolved_torrent_bytes(&id).unwrap();
    let leeching = add(&mut leecher, &id, &leech_dir);
    let handle = leeching.as_ref().expect("leecher handle");
    wait_for("download", || handle.stats().finished);

    // A hybrid's data does not wait for the piece layers.
    let resolved = || leecher.resolved_torrent_bytes(&id).unwrap();
    wait_for("piece layers", || resolved().len() > before.len());
    let after = resolved();
    let report = verify_torrent(&after, &leech_dir, None).unwrap();
    assert!(report.complete, "{}", report.summary());
    // What a restart needs is found under the job's id.
    assert_ne!(leecher.resume_data(&leeching), b"null");
}

#[test]
fn a_v2_magnet_downloads_and_learns_its_piece_layers() {
    download_from_btmh("magnet", V2_MULTI);
}

#[test]
fn a_btmh_magnet_of_a_hybrid_torrent_downloads() {
    download_from_btmh("magnet-hybrid", HYBRID_MULTI);
}
