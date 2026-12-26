#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::peersession::{decode_source, encode_source, Source};

#[test]
fn magnet_source_round_trip() {
    let source = Source::Magnet {
        link: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_owned(),
    };
    let bytes = encode_source(&source);
    assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_ok());
    assert_eq!(decode_source(&bytes).unwrap(), source);
}

#[test]
fn torrent_bytes_source_round_trip() {
    let source = Source::TorrentBytes {
        bytes: vec![0x64, 0x38, 0x3a, 0x65, 0x65],
    };
    let bytes = encode_source(&source);
    assert_eq!(decode_source(&bytes).unwrap(), source);
}

#[test]
fn corrupt_source_rejected() {
    assert!(decode_source(b"{ not json").is_err());
    assert!(decode_source(b"null").is_err());
    assert!(decode_source(b"{}").is_err());
}

#[test]
fn add_honours_remembered_output_dir() {
    use pixeltorrent::engine::Backend;
    use pixeltorrent::peersession::{PeerSession, Source};

    let base = std::env::temp_dir().join(format!("pixeltorrent-peerdir-{}", std::process::id()));
    temp::prepare(&base);
    let session_dir = base.join("session");
    let picked = base.join("picked");
    std::fs::create_dir_all(&picked).unwrap();
    let mut backend = PeerSession::new_ephemeral(session_dir).unwrap();
    // Single-piece torrent: pieces field is 20 zero bytes (never fetched, no peers).
    let mut bytes =
        b"d8:announce0:4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
    let id = meta.info_hash.as_string();
    backend.set_output_dir(&id, picked.to_string_lossy().into_owned());
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    let handle = backend.add_torrent(&id).unwrap().expect("handle");
    assert_eq!(handle.output_folder(), picked.as_path());
}

#[test]
fn add_spec_applies_folder_selection_and_priorities() {
    use pixeltorrent::engine::{AddSpec, Backend};
    use pixeltorrent::peersession::{PeerSession, Source};

    let base = std::env::temp_dir().join(format!("pixeltorrent-peerspec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let save = base.join("save");
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    // Two 1-byte files in one piece, named under a "Show" folder.
    let mut bytes = b"d8:announce0:4:infod5:filesld6:lengthi1e4:pathl1:a5:a.txteed6:lengthi1e4:pathl1:b5:b.txteee4:name4:Show12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
    let id = meta.info_hash.as_string();
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    backend.configure_add(
        &id,
        &AddSpec {
            output_dir: save.to_string_lossy().into_owned(),
            folder: "Show".to_owned(),
            only_files: Some(vec![1]),
            file_priorities: Some(vec![1, 0]),
            sequential: None,
        },
    );
    let handle = backend.add_torrent(&id).unwrap().expect("handle");
    assert_eq!(handle.output_folder(), save.join("Show"));
    assert_eq!(handle.only_files(), Some(vec![1]));
    assert_eq!(handle.file_priorities().as_deref(), Some(&[1usize, 0][..]));
}

#[test]
fn magnet_without_metadata_is_not_ready() {
    use pixeltorrent::engine::{Backend, EngineError};
    use pixeltorrent::peersession::{PeerSession, Source};

    let base = std::env::temp_dir().join(format!("pixeltorrent-peernr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    let id = "0123456789abcdef0123456789abcdef01234567";
    backend.remember_source(
        id,
        Source::Magnet {
            link: format!("magnet:?xt=urn:btih:{id}"),
        },
    );
    let err = backend.add_torrent(id).err().expect("not ready");
    assert!(
        matches!(err, EngineError::NotReady(ref got) if got == id),
        "unexpected error: {err}"
    );
}

#[test]
fn have_pieces_has_one_entry_per_piece() {
    use pixeltorrent::engine::Backend;
    use pixeltorrent::peersession::{PeerSession, Source};

    let base = std::env::temp_dir().join(format!("pixeltorrent-peerbits-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    let mut bytes =
        b"d8:announce0:4:infod6:lengthi1e4:name5:y.txt12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    let id = librqbit::torrent_from_bytes(&bytes)
        .unwrap()
        .info_hash
        .as_string();
    backend.remember_source(&id, Source::TorrentBytes { bytes });
    let handle = backend.add_torrent(&id).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // The bitfield appears once the initial file check is over.
    let pieces = loop {
        if let Some(pieces) = backend.have_pieces(&handle) {
            break pieces;
        }
        assert!(std::time::Instant::now() < deadline, "never initialized");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(pieces.have, vec![false]);
}

#[test]
fn private_torrents_get_no_extra_trackers() {
    use pixeltorrent::engine::{Backend, RememberSource};
    use pixeltorrent::peersession::PeerSession;

    let base = std::env::temp_dir().join(format!("pixeltorrent-peerpriv-{}", std::process::id()));
    temp::prepare(&base);
    let mut backend = PeerSession::new_ephemeral(base.join("session")).unwrap();
    let extra = "http://127.0.0.1:9/extra";
    backend.set_trackers(vec![extra.to_owned()]);
    let torrent = |name: &str, private: &str| {
        let mut bytes = format!(
            "d8:announce22:http://127.0.0.1:9/own4:infod6:lengthi1e4:name5:{name}\
             12:piece lengthi16384e6:pieces20:"
        )
        .into_bytes();
        bytes.extend_from_slice(&[0u8; 20]);
        bytes.extend_from_slice(private.as_bytes());
        bytes.extend_from_slice(b"ee");
        let id = librqbit::torrent_from_bytes(&bytes)
            .unwrap()
            .info_hash
            .as_string();
        (id, bytes)
    };
    for (name, flag, magnet, private) in [
        ("p.txt", "7:privatei1e", false, true),
        ("m.txt", "7:privatei1e", true, true),
        ("o.txt", "", false, false),
    ] {
        let (id, bytes) = torrent(name, flag);
        if magnet {
            let link = format!("magnet:?xt=urn:btih:{id}");
            let source = encode_source(&Source::Magnet { link });
            backend.remember_restored(&id, &source, Some(&bytes));
        } else {
            backend.remember_torrent_bytes(&id, bytes);
        }
        let handle = backend.add_torrent(&id).unwrap();
        let added = handle.as_ref().expect("handle");
        let used = added.shared().trackers.iter().any(|t| t.as_str() == extra);
        assert_eq!(used, !private, "{name}");
        let shown = backend.tracker_rows(&handle, &id);
        assert_eq!(shown.iter().any(|r| r.url == extra), !private, "{name}");
    }
}
