//! BitTorrent v2 and hybrid torrents (BEP 52). The `.torrent` fixtures are the
//! engine's libtorrent-made ones; their file contents are generated here.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pixeltorrent::commands::{add_magnet, check_magnet_new, copy_fields};
use pixeltorrent::engine::{AddOptions, AddSpec, Backend, Engine, EngineCaps, JobState};
use pixeltorrent::guarded_storage::{file_id, folder_id, Expect};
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

#[test]
fn a_hybrid_is_not_added_twice_under_its_other_hash() {
    let dir = fresh_dir("twice");
    let mut engine = engine(&dir);
    let (id, v2) = hashes(HYBRID_MULTI);
    engine.backend().remember_source(
        &id,
        Source::TorrentBytes {
            bytes: HYBRID_MULTI.to_vec(),
        },
    );
    let save = dir.join("save").to_string_lossy().into_owned();
    engine
        .add(id.clone(), "Show".to_owned(), save.clone())
        .unwrap();

    let by_v2 = format!("magnet:?xt=urn:btmh:1220{v2}");
    assert_eq!(
        check_magnet_new(&engine, &by_v2).unwrap_err().code,
        "duplicate"
    );
    let added = add_magnet(&mut engine, &by_v2, &save, ContentLayout::Original).unwrap();
    assert_eq!(added, id);
    assert_eq!(engine.jobs().len(), 1);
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
            sequential: None,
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
    // Longer than in the torrent, other content, and also in the library.
    let (episode, library) = (content("episode", 1_200_000), dir.join("episode.mkv"));
    std::fs::write(&library, &episode).unwrap();
    std::fs::hard_link(&library, leech_dir.join("z_big.bin")).unwrap();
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
    // The layers arrive file by file, so the first growth is not all of them.
    wait_for("piece layers", || {
        let now = resolved();
        now.len() > before.len() && verify_torrent(&now, &leech_dir, None).is_ok()
    });
    let after = resolved();
    let report = verify_torrent(&after, &leech_dir, None).unwrap();
    assert!(report.complete, "{}", report.summary());
    assert!(std::fs::read(&library).unwrap() == episode);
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

/// The torrent of `known` over its own whole files in `save/Show`, checked.
fn open_over_files(
    dir: &Path,
    id: &str,
    link: Option<String>,
    known: &[u8],
) -> Engine<PeerSession> {
    write_files(&dir.join("save/Show"), &MULTI_FILES);
    let mut engine = engine(dir);
    match link {
        Some(link) => {
            let source = pixeltorrent::peersession::encode_source(&Source::Magnet { link });
            let backend = engine.backend_mut();
            backend.remember_restored(id, &source, Some(known));
        }
        None => engine.backend().remember_source(
            id,
            Source::TorrentBytes {
                bytes: known.to_vec(),
            },
        ),
    }
    let options = AddOptions {
        layout: ContentLayout::Subfolder,
        ..Default::default()
    };
    let save = dir.join("save").to_string_lossy().into_owned();
    engine
        .add_with_options(id.to_owned(), "Show".to_owned(), save, options)
        .unwrap();
    wait_for("checked", || {
        engine.tick_elapsed(1);
        let job = &engine.jobs()[0];
        job.downloaded_bytes > 0 && matches!(job.state, JobState::Active | JobState::Done)
    });
    engine
}

/// Another file of the same length gets the name.
fn replace(dir: &Path, path: &Path, data: &[u8]) {
    let other = dir.join("other.bin");
    std::fs::write(&other, data).unwrap();
    std::fs::rename(&other, path).unwrap();
}

#[test]
fn delete_data_checks_v2_files_by_their_piece_hashes() {
    for (tag, torrent) in [("v2", V2_MULTI), ("hybrid", HYBRID_MULTI)] {
        let dir = fresh_dir(&format!("delete-{tag}"));
        let (id, _) = hashes(torrent);
        let mut engine = open_over_files(&dir, &id, None, torrent);
        let show = dir.join("save/Show");
        // Files start on a whole piece, so this one is far from the sum of the
        // lengths before it.
        let copied = "ünïcødé/日本語.bin";
        replace(&dir, &show.join(copied), &content(copied, 70_000));
        replace(&dir, &show.join("a/exact.bin"), &content("mine", 131_072));

        let note = engine.remove(&id, true).unwrap().expect("a note");

        assert!(note.contains("not the ones"), "{tag}: {note}");
        assert!(show.join("a/exact.bin").exists(), "{tag}");
        assert!(!show.join(copied).exists(), "{tag}");
        assert!(!show.join("a/small.bin").exists(), "{tag}");
    }
}

/// Nothing to compare a replaced file with, so it stays.
#[test]
fn delete_data_keeps_a_replaced_v2_file_while_its_piece_hashes_are_unknown() {
    let dir = fresh_dir("delete-layers");
    let (id, v2) = hashes(V2_MULTI);
    let link = format!("magnet:?xt=urn:btmh:1220{v2}");
    let mut engine = open_over_files(&dir, &id, Some(link), &without_layers(V2_MULTI));
    let at = dir.join("save/Show/z_big.bin");
    let same = content("z_big.bin", 1_100_000);
    replace(&dir, &at, &same);

    let note = engine.remove(&id, true).unwrap().expect("a note");

    assert!(note.contains("not the ones"), "{note}");
    assert!(std::fs::read(&at).unwrap() == same);
}

/// A hybrid named by its `btmh` hash has its piece list under the v1 hash.
#[test]
fn a_moved_hybrid_does_not_trust_the_piece_list_of_the_old_place() {
    let dir = fresh_dir("stale-list");
    let (v1, v2) = hashes(HYBRID_MULTI);
    let id = v2[..40].to_owned();
    let config = SessionConfig {
        enable_incoming: false,
        dht_enabled: false,
        lsd_enabled: false,
        disable_trackers: true,
        fastresume_dir: Some(dir.join("lists")),
        ..SessionConfig::default()
    };
    let mut session = PeerSession::new_with_config(dir.join("default"), config).unwrap();
    session.remember_source(
        &id,
        Source::TorrentBytes {
            bytes: HYBRID_MULTI.to_vec(),
        },
    );
    let (old, new) = (dir.join("old"), dir.join("new"));
    write_files(&old, &MULTI_FILES);
    write_files(&new, &MULTI_FILES);
    let handle = add(&mut session, &id, &old);
    wait_for("the first check", || {
        handle.as_ref().unwrap().stats().finished
    });
    session.remove_torrent(&handle).unwrap();
    let list = dir.join("lists").join(format!("{v1}.bitv"));
    assert!(list.exists());

    // Whole at the start, so that a look at the first pieces finds nothing.
    flip_byte(&new.join("z_big.bin"), 1_000_000);
    let plan = verify_torrent(HYBRID_MULTI, &new, None).unwrap().files;
    let plan = plan.iter().map(|f| {
        if f.path.starts_with(".pad") {
            return Expect::Padding;
        }
        let file = std::fs::File::open(new.join(&f.path)).unwrap();
        let meta = file.metadata().unwrap();
        Expect::Protected {
            len: meta.len(),
            mtime: meta.modified().unwrap(),
            id: file_id(&file).unwrap(),
        }
    });
    let root_id = folder_id(&new).unwrap();
    let handle = session
        .add_guarded(&id, &new, root_id, plan.collect())
        .unwrap();
    wait_for("the second check", || !session.is_checking(&handle));
    let have = session.have_pieces(&handle).unwrap().have;
    assert_eq!(have.iter().filter(|have| !**have).count(), 1);
}
