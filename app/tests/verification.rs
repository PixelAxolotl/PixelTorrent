use pixeltorrent::create::{create, CreateInput};
use pixeltorrent::verification::{sha1, verify_torrent, FileOutcome, PieceOutcome};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-verify-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u8).wrapping_mul(31).wrapping_add(seed)) ^ (i >> 8) as u8)
        .collect()
}

fn make_torrent(content: &Path) -> Vec<u8> {
    let made = create(&CreateInput {
        source: content.to_string_lossy().into_owned(),
        piece: "16 KiB".into(),
        ..Default::default()
    })
    .unwrap();
    std::fs::read(&made.path).unwrap()
}

fn hex(bytes: [u8; 20]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn sha1_matches_known_vectors() {
    assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(
        hex(sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        hex(sha1(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );
}

#[test]
fn complete_multi_file_torrent_verifies() {
    let dir = fresh_dir("complete");
    let content = dir.join("Show");
    std::fs::create_dir_all(content.join("sub")).unwrap();
    std::fs::write(content.join("a.bin"), pattern(20000, 1)).unwrap();
    std::fs::write(content.join("sub/b.bin"), pattern(10000, 2)).unwrap();
    let torrent = make_torrent(&content);

    let report = verify_torrent(&torrent, &content, None).unwrap();
    assert!(report.complete, "{}", report.summary());
    assert_eq!(report.verified_pieces, 2);
    assert_eq!(report.missing_pieces, 0);
    assert_eq!(report.damaged_pieces, 0);
    assert_eq!(report.skipped_pieces, 0);
    assert_eq!(report.verified_files(), 2);
    assert_eq!(report.missing_files(), 0);
    assert_eq!(report.damaged_files(), 0);
    assert!(report
        .pieces
        .iter()
        .all(|p| p.outcome == PieceOutcome::Verified));
    assert!(report.files.iter().all(|f| f.outcome == FileOutcome::Ok));
    assert!(report.summary().contains("All 2 pieces verified"));
    assert_eq!(report.total_bytes, 30000);
    assert_eq!(report.piece_length, 16 * 1024);
    let paths: Vec<&str> = report.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.iter().any(|p| p.ends_with("a.bin")));
    assert!(paths
        .iter()
        .any(|p| p.contains("sub") && p.ends_with("b.bin")));
}

#[test]
fn corrupted_bytes_are_reported_as_damaged_pieces_and_files() {
    let dir = fresh_dir("damaged");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    let mut data = pattern(20000, 3);
    std::fs::write(content.join("a.bin"), &data).unwrap();
    std::fs::write(content.join("b.bin"), pattern(10000, 4)).unwrap();
    let torrent = make_torrent(&content);

    data[10] ^= 0xff;
    std::fs::write(content.join("a.bin"), &data).unwrap();
    let report = verify_torrent(&torrent, &content, None).unwrap();
    assert!(!report.complete);
    assert_eq!(report.damaged_pieces, 1);
    assert_eq!(report.missing_pieces, 0);
    assert!(report.verified_pieces >= 1);
    let damaged: Vec<&str> = report
        .files
        .iter()
        .filter(|f| f.outcome == FileOutcome::Damaged)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(damaged.len(), 1, "{:?}", report.files);
    assert!(damaged[0].ends_with("a.bin"));
    assert_eq!(report.damaged_files(), 1);
    assert_eq!(report.damaged_or_missing_pieces(), 1);
    assert!(report.summary().contains("1 damaged piece"));
    assert!(report.summary().contains("1 affected file"));
}

#[test]
fn missing_files_are_reported_as_missing_pieces() {
    let dir = fresh_dir("missing");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("a.bin"), pattern(20000, 5)).unwrap();
    std::fs::write(content.join("b.bin"), pattern(10000, 6)).unwrap();
    let torrent = make_torrent(&content);

    std::fs::remove_file(content.join("b.bin")).unwrap();
    let report = verify_torrent(&torrent, &content, None).unwrap();
    assert!(!report.complete);
    assert_eq!(report.missing_pieces, 1);
    assert_eq!(report.damaged_pieces, 0);
    assert_eq!(report.verified_pieces, 1);
    assert!(report.missing_files() >= 1);
    assert!(report
        .files
        .iter()
        .any(|f| f.path.ends_with("b.bin") && f.outcome == FileOutcome::Missing));
    assert_eq!(report.missing_files() + report.damaged_files(), 2);
    assert_eq!(report.damaged_or_missing_pieces(), 1);
    assert!(report.summary().contains("1 missing piece"));
    assert!(report.summary().contains("1 verified"));
}

#[test]
fn unreadable_file_is_damaged_not_missing() {
    let dir = fresh_dir("unreadable");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    std::fs::write(content.join("a.bin"), pattern(1000, 7)).unwrap();
    let torrent = make_torrent(&content);

    // Replace the file with a directory so opening/reading it fails with an
    // I/O error rather than "not found".
    std::fs::remove_file(content.join("a.bin")).unwrap();
    std::fs::create_dir(content.join("a.bin")).unwrap();
    let report = verify_torrent(&torrent, &content, None).unwrap();
    assert!(!report.complete);
    assert_eq!(report.missing_pieces, 0, "{}", report.summary());
    assert_eq!(report.damaged_pieces, 1);
    assert_eq!(report.files[0].outcome, FileOutcome::Damaged);
    assert_eq!(report.pieces[0].outcome, PieceOutcome::Damaged);
}

#[test]
fn selected_subset_skips_unselected_files() {
    let dir = fresh_dir("subset");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    // Each file is exactly one piece so the subset verifies cleanly.
    std::fs::write(content.join("f0.bin"), pattern(16384, 8)).unwrap();
    std::fs::write(content.join("f1.bin"), pattern(16384, 9)).unwrap();
    let torrent = make_torrent(&content);
    let selected: HashSet<usize> = [1].into_iter().collect();

    let report = verify_torrent(&torrent, &content, Some(&selected)).unwrap();
    assert!(report.complete, "{}", report.summary());
    assert_eq!(report.verified_pieces, 1);
    assert_eq!(report.skipped_pieces, 1);
    assert_eq!(report.files[0].outcome, FileOutcome::Skipped);
    assert_eq!(report.files[1].outcome, FileOutcome::Ok);
    assert_eq!(report.pieces[0].outcome, PieceOutcome::Skipped);
    assert_eq!(report.pieces[1].outcome, PieceOutcome::Verified);
    assert!(report.summary().contains("All 1 piece verified"));

    // Unselected file can be absent and the selection still completes.
    std::fs::remove_file(content.join("f0.bin")).unwrap();
    let report = verify_torrent(&torrent, &content, Some(&selected)).unwrap();
    assert!(report.complete, "{}", report.summary());

    // Damage to the selected file is still caught.
    let mut data = std::fs::read(content.join("f1.bin")).unwrap();
    data[5] ^= 0xaa;
    std::fs::write(content.join("f1.bin"), data).unwrap();
    let report = verify_torrent(&torrent, &content, Some(&selected)).unwrap();
    assert!(!report.complete);
    assert_eq!(report.damaged_pieces, 1);
    assert_eq!(report.files[1].outcome, FileOutcome::Damaged);
    assert_eq!(report.files[0].outcome, FileOutcome::Skipped);
}

#[test]
fn selected_file_sharing_a_piece_with_absent_unselected_file_still_completes() {
    let dir = fresh_dir("shared-piece");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    // 10 KiB + 10 KiB with 16 KiB pieces: piece 0 spans both files, piece 1
    // belongs only to f1. Select f1 and remove f0 (as a destination copy of
    // only the selected file would look).
    std::fs::write(content.join("f0.bin"), pattern(10000, 20)).unwrap();
    std::fs::write(content.join("f1.bin"), pattern(10000, 21)).unwrap();
    let torrent = make_torrent(&content);
    let selected: HashSet<usize> = [1].into_iter().collect();

    std::fs::remove_file(content.join("f0.bin")).unwrap();
    let report = verify_torrent(&torrent, &content, Some(&selected)).unwrap();
    assert!(report.complete, "{}", report.summary());
    assert_eq!(report.files[0].outcome, FileOutcome::Skipped);
    assert_eq!(report.files[1].outcome, FileOutcome::Ok);
    assert_eq!(report.pieces[0].outcome, PieceOutcome::Skipped);
    assert_eq!(report.pieces[1].outcome, PieceOutcome::Verified);

    // Damage inside f1's own piece is still caught.
    let mut data = std::fs::read(content.join("f1.bin")).unwrap();
    data[7000] ^= 0x55;
    std::fs::write(content.join("f1.bin"), data).unwrap();
    let report = verify_torrent(&torrent, &content, Some(&selected)).unwrap();
    assert!(!report.complete);
    assert_eq!(report.files[1].outcome, FileOutcome::Damaged);
}
