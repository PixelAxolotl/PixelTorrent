mod common;

use pixeltorrent::engine::{Backend, Engine, EngineCaps};
use pixeltorrent::peersession::{ListedFile, PeerSession, Source};
use pixeltorrent::store::Store;

/// Minimal valid single-file torrent: 1 byte named x.txt, one zero piece.
fn torrent_bytes() -> Vec<u8> {
    let mut v =
        b"d8:announce8:http://x4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:"
            .to_vec();
    v.extend_from_slice(&[0u8; 20]);
    v.extend_from_slice(b"ee");
    v
}

#[test]
fn delete_missing_is_noop_and_readd_works() {
    let dir = std::env::temp_dir().join(format!("pt-redel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let store = Store::open(&dir).unwrap();

    // Backend level: deleting an already-gone torrent must succeed, so a
    // stale handle can never strand the engine job ("already in list" on
    // re-add, "not in db" on re-delete).
    let mut backend = PeerSession::new_ephemeral(dir.join("data")).unwrap();
    let bytes = torrent_bytes();
    backend.remember_source(
        "bb",
        Source::TorrentBytes {
            bytes: bytes.clone(),
        },
    );
    let handle = backend.add_torrent("bb").unwrap();
    backend.remove_torrent(&handle).unwrap();
    backend.remove_torrent(&handle).unwrap();

    // Engine level: full add -> remove -> re-add -> remove cycle.
    backend.remember_source("bb", Source::TorrentBytes { bytes });
    let mut engine = Engine::new(
        backend,
        store,
        EngineCaps {
            per_torrent: 50,
            total: 200,
            max_active: 5,
        },
    );
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    engine.remove("bb", false).unwrap();
    engine
        .add("bb".into(), "x".to_owned(), String::new())
        .unwrap();
    engine.remove("bb", false).unwrap();
    assert!(engine.jobs().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_torrent_added_again_does_not_get_the_old_file_selection() {
    let dir = common::fresh_dir("readd");
    let backend = common::Fake {
        files: ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(index, path)| ListedFile {
                index,
                path: path.to_owned(),
                len: 1,
            })
            .collect(),
        ..Default::default()
    };
    let mut engine = common::engine_with(&dir, backend, 5);
    engine.add("aa".into(), "x".into(), String::new()).unwrap();
    engine.set_only_files("aa", [0].into()).unwrap();
    engine.set_file_priorities("aa", vec![1, 0]).unwrap();
    engine.remove("aa", false).unwrap();
    engine.add("aa".into(), "x".into(), String::new()).unwrap();
    let (_, spec) = engine.backend().specs.last().unwrap();
    assert_eq!(spec.only_files, None);
    assert_eq!(spec.file_priorities, None);
}
