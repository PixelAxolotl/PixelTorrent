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
    std::fs::create_dir_all(&base).unwrap();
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
