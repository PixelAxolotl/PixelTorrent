use pixeltorrent::create::*;
use pixeltorrent::verification::verify_torrent;

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pt-create-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn piece_labels() {
    assert_eq!(parse_piece("Auto").unwrap(), None);
    assert_eq!(parse_piece("").unwrap(), None);
    assert_eq!(parse_piece("256 KiB").unwrap(), Some(256 * 1024));
    assert_eq!(parse_piece("4 MiB").unwrap(), Some(4 * 1024 * 1024));
    assert!(parse_piece("300 KiB").is_err(), "not a power of two");
    assert!(parse_piece("8 KiB").is_err(), "too small");
    assert!(parse_piece("4 GiB").is_err());
    assert!(parse_piece("big").is_err());
}

#[test]
fn auto_piece_grows_with_size() {
    assert_eq!(auto_piece_length(1), 16 * 1024);
    assert_eq!(auto_piece_length(100 * 1024 * 1024), 128 * 1024);
    assert_eq!(auto_piece_length(50 * 1024 * 1024 * 1024), 16 * 1024 * 1024);
}

#[test]
fn trackers_and_seeds_are_validated() {
    let t = parse_trackers(
        "udp://a.example:6969/announce\n\n  http://b.example/ann \nudp://a.example:6969/announce",
    )
    .unwrap();
    assert_eq!(t.len(), 2);
    assert!(parse_trackers("ftp://x").is_err());
    assert!(parse_trackers("not a url").is_err());
    assert_eq!(parse_web_seeds("https://a/x/ http://b/y").unwrap().len(), 2);
    assert!(parse_web_seeds("udp://a").is_err());
}

#[test]
fn url_list_is_spliced_last() {
    let out = append_url_list(b"d4:infod1:ai1eee".to_vec(), &["http://a/b".into()]);
    assert_eq!(out, b"d4:infod1:ai1ee8:url-listl10:http://a/bee".to_vec());
    assert_eq!(append_url_list(b"de".to_vec(), &[]), b"de".to_vec());
}

#[test]
fn creates_a_valid_torrent_for_a_folder() {
    let d = dir("folder");
    let src = d.join("Show");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.bin"), vec![1u8; 70_000]).unwrap();
    std::fs::write(src.join("sub/b.bin"), vec![2u8; 30_000]).unwrap();
    let made = create(&CreateInput {
        source: src.to_string_lossy().into_owned(),
        trackers: "udp://t.example:1337/announce".into(),
        comment: "hello".into(),
        web_seeds: "https://seed.example/files/".into(),
        piece: "16 KiB".into(),
        private: true,
        format: Format::V1,
    })
    .unwrap();
    assert_eq!(made.path, d.join("Show.torrent"));
    assert_eq!(made.total_bytes, 100_000);
    assert_eq!(made.piece_length, 16 * 1024);
    let bytes = std::fs::read(&made.path).unwrap();
    let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
    assert_eq!(meta.info_hash.as_string(), made.info_hash);
    assert!(meta.info.data.private);
    assert_eq!(meta.info.data.piece_length, 16 * 1024);
    assert_eq!(meta.info.data.files.as_ref().unwrap().len(), 2);
    assert_eq!(meta.comment.as_ref().unwrap().as_ref(), b"hello");
    assert!(meta.created_by.is_some() && meta.creation_date.is_some());
    assert!(String::from_utf8_lossy(&bytes).contains("8:url-listl"));
    // A second run does not overwrite.
    let again = create(&CreateInput {
        source: src.to_string_lossy().into_owned(),
        trackers: "udp://t.example:1337/announce".into(),
        piece: "Auto".into(),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(again.path, d.join("Show (2).torrent"));
    let raw2 = std::fs::read(&again.path).unwrap();
    assert!(
        !librqbit::torrent_from_bytes(&raw2)
            .unwrap()
            .info
            .data
            .private
    );
}

#[test]
fn creates_a_single_file_torrent_and_rejects_bad_input() {
    let d = dir("single");
    let f = d.join("one.iso");
    std::fs::write(&f, vec![9u8; 40_000]).unwrap();
    let made = create(&CreateInput {
        source: f.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap();
    let raw = std::fs::read(&made.path).unwrap();
    let meta = librqbit::torrent_from_bytes(&raw).unwrap();
    assert_eq!(meta.info.data.length, Some(40_000));

    assert!(create(&CreateInput::default()).is_err());
    assert!(create(&CreateInput {
        source: d.join("nope").to_string_lossy().into_owned(),
        ..Default::default()
    })
    .is_err());
    let empty = d.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(create(&CreateInput {
        source: empty.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .is_err());
    let err = create(&CreateInput {
        source: f.to_string_lossy().into_owned(),
        private: true,
        ..Default::default()
    })
    .unwrap_err();
    assert!(err.message.contains("tracker"), "{}", err.message);
}

#[test]
fn a_torrent_without_trackers_has_no_announce_list() {
    let file = std::env::temp_dir().join(format!("pt-create-notracker-{}", std::process::id()));
    std::fs::write(&file, b"data").unwrap();
    let made = create(&CreateInput {
        source: file.to_string_lossy().into_owned(),
        ..Default::default()
    })
    .unwrap();
    let bytes = std::fs::read(&made.path).unwrap();
    assert!(!bytes.windows(13).any(|w| w == b"announce-list"));
}

#[test]
fn creates_v2_and_hybrid_torrents_that_check_out() {
    for (format, label) in [(Format::Hybrid, "hybrid"), (Format::V2, "v2")] {
        let d = dir(label);
        let src = d.join("Show");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        // Longer than a piece, shorter, empty, and exactly one piece.
        let files: &[(&str, usize)] = &[
            ("a.bin", 200_000),
            ("b.bin", 1_000),
            ("empty", 0),
            ("sub/c.bin", 32 * 1024),
        ];
        for (name, len) in files {
            let data: Vec<u8> = (0..*len).map(|i| (i % 251) as u8).collect();
            std::fs::write(src.join(name), data).unwrap();
        }
        let made = create(&CreateInput {
            source: src.to_string_lossy().into_owned(),
            piece: "32 KiB".into(),
            trackers: "udp://t.example:1337/announce".into(),
            format,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(made.pieces, 7 + 1 + 1);
        let bytes = std::fs::read(&made.path).unwrap();
        let meta = librqbit::torrent_from_bytes(&bytes).unwrap();
        // The hash tree of every file against `piece layers`.
        meta.validate_with_piece_layers().unwrap();
        let v2 = meta.info_hash_v2.unwrap();
        let listed = match format {
            Format::V2 => v2.truncate_for_dht(),
            _ => meta.info_hash,
        };
        assert_eq!(made.info_hash, listed.as_string());
        // And the files against the hashes.
        let report = verify_torrent(&bytes, &src, None).unwrap();
        assert!(report.complete, "{}", report.summary());
    }
}
