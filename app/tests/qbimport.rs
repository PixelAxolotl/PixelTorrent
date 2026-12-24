#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::engine::data_folder_name;
use pixeltorrent::qbimport::{parse_fastresume, scan_backup_dir, ImportIssue};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_root() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-qbimport-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

struct Guard {
    root: PathBuf,
}

impl Guard {
    fn new() -> Self {
        Self { root: fresh_root() }
    }

    fn backup(&self) -> PathBuf {
        let d = self.root.join("BT_backup");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn data(&self) -> PathBuf {
        let d = self.root.join("data");
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

// Tiny bencode writer so fixtures never hand-count byte lengths.
fn enc_bytes(s: &[u8]) -> Vec<u8> {
    let mut out = format!("{}:", s.len()).into_bytes();
    out.extend_from_slice(s);
    out
}

fn enc_int(i: i64) -> Vec<u8> {
    format!("i{i}e").into_bytes()
}

fn enc_list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![b'l'];
    for i in items {
        out.extend_from_slice(i);
    }
    out.push(b'e');
    out
}

fn enc_dict(pairs: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![b'd'];
    for (k, v) in pairs {
        out.extend_from_slice(&enc_bytes(k.as_bytes()));
        out.extend_from_slice(v);
    }
    out.push(b'e');
    out
}

fn enc_str_val(s: &str) -> Vec<u8> {
    enc_bytes(s.as_bytes())
}

fn single_info(name: &str, len: u64) -> Vec<u8> {
    enc_dict(&[
        ("length", enc_int(len as i64)),
        ("name", enc_str_val(name)),
        ("piece length", enc_int(16384)),
        ("pieces", enc_bytes(&[0u8; 20])),
    ])
}

fn multi_info(name: &str, files: &[(&[&str], u64)]) -> Vec<u8> {
    let mut enc_files = Vec::new();
    for (parts, len) in files {
        let path = enc_list(
            &parts
                .iter()
                .map(|p| enc_bytes(p.as_bytes()))
                .collect::<Vec<_>>(),
        );
        enc_files.push(enc_dict(&[
            ("length", enc_int(*len as i64)),
            ("path", path),
        ]));
    }
    enc_dict(&[
        ("files", enc_list(&enc_files)),
        ("name", enc_str_val(name)),
        ("piece length", enc_int(16384)),
        ("pieces", enc_bytes(&[0u8; 20])),
    ])
}

fn torrent_bytes(info: Vec<u8>) -> Vec<u8> {
    enc_dict(&[
        ("announce", enc_str_val("http://example.com/announce")),
        ("info", info),
    ])
}

fn fastresume_bytes(save_path: &str, paused: bool) -> Vec<u8> {
    enc_dict(&[
        ("paused", enc_int(i64::from(paused))),
        ("qBt-category", enc_str_val("music")),
        ("qBt-tags", enc_str_val("keep")),
        ("save_path", enc_str_val(save_path)),
    ])
}

fn infohash_of(torrent: &[u8]) -> String {
    librqbit::torrent_from_bytes(torrent)
        .unwrap()
        .info_hash
        .as_string()
}

fn write_torrent_named(backup: &Path, stem: &str, torrent: &[u8]) -> PathBuf {
    let p = backup.join(format!("{stem}.torrent"));
    std::fs::write(&p, torrent).unwrap();
    p
}

#[test]
fn fastresume_fields_parse() {
    let save = if cfg!(windows) { "C:\\dl" } else { "/tmp/dl" };
    let bytes = enc_dict(&[
        (
            "mapped_files",
            enc_list(&[enc_str_val("a"), enc_str_val("b")]),
        ),
        ("paused", enc_int(1)),
        ("qBt-category", enc_str_val("music")),
        ("qBt-tags", enc_str_val("keep")),
        ("save_path", enc_str_val(save)),
        ("unknown_future_key", enc_int(7)),
    ]);
    let fr = parse_fastresume(&bytes).unwrap();
    assert_eq!(fr.save_path, save);
    assert!(fr.paused);
    assert_eq!(fr.category.as_deref(), Some("music"));
    assert_eq!(fr.tags.as_deref(), Some("keep"));
    assert_eq!(fr.mapped_files, vec!["a".to_owned(), "b".to_owned()]);
}

#[test]
fn fastresume_alt_key_spellings() {
    let bytes = enc_dict(&[
        ("qBt-paused", enc_int(1)),
        ("qBt-savePath", enc_str_val("/tmp/alt")),
    ]);
    let fr = parse_fastresume(&bytes).unwrap();
    assert_eq!(fr.save_path, "/tmp/alt");
    assert!(fr.paused);
}

#[test]
fn fastresume_corrupt_inputs_fail() {
    assert!(parse_fastresume(b"garbage").is_err());
    assert!(parse_fastresume(b"i42e").is_err());
    // No save_path.
    assert!(parse_fastresume(&enc_dict(&[("paused", enc_int(0))])).is_err());
    // Empty save_path.
    assert!(parse_fastresume(&enc_dict(&[("save_path", enc_str_val("  "))])).is_err());
    // Truncated dict.
    let mut cut = enc_dict(&[("save_path", enc_str_val("/tmp/x"))]);
    cut.pop();
    assert!(parse_fastresume(&cut).is_err());
}

#[test]
fn scan_single_file_flat_layout() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("hello.txt", 5));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&data.to_string_lossy(), false),
    )
    .unwrap();
    std::fs::write(data.join("hello.txt"), b"12345").unwrap();

    let entries = scan_backup_dir(&backup, "/fallback").unwrap();
    assert_eq!(entries.len(), 1);
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(plan.info_hash, hash);
    assert_eq!(plan.name, "hello.txt");
    assert!(!plan.fast_resume.as_ref().unwrap().paused);
    assert_eq!(
        plan.save_path,
        data.to_string_lossy(),
        "save_path comes from fastresume"
    );
    assert_eq!(
        plan.content_root, data,
        "flat file sits directly under save_path"
    );
    assert!(
        !plan.engine_layout_ok,
        "engine always uses output_dir/folder, flat layout differs"
    );
    assert_eq!(plan.file_check.total, 1);
    assert_eq!(plan.file_check.present_full, 1);
    assert!(plan.file_check.missing.is_empty());
    assert!(
        plan.issues
            .iter()
            .any(|i| matches!(i, ImportIssue::EngineLayoutMismatch { .. })),
        "layout mismatch is reported: {:?}",
        plan.issues
    );
}

#[test]
fn scan_multi_file_subfolder_full_and_missing() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(multi_info(
        "pack",
        &[(&["sub", "a.bin"], 3), (&["b.bin"], 4)],
    ));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&data.to_string_lossy(), true),
    )
    .unwrap();
    std::fs::create_dir_all(data.join("pack").join("sub")).unwrap();
    std::fs::write(data.join("pack").join("sub").join("a.bin"), b"abc").unwrap();
    std::fs::write(data.join("pack").join("b.bin"), b"xy").unwrap(); // short: 2 of 4

    let entries = scan_backup_dir(&backup, "/fallback").unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(plan.content_root, data.join("pack"));
    assert!(plan.engine_layout_ok, "subfolder matches engine layout");
    assert!(plan.fast_resume.as_ref().unwrap().paused);
    assert_eq!(plan.file_check.total, 2);
    assert_eq!(plan.file_check.present_full, 1);
    assert!(plan.file_check.missing.is_empty());
    assert_eq!(plan.file_check.short.len(), 1);
    assert!(plan.file_check.short[0].ends_with("b.bin"));
    assert!(
        plan.issues
            .iter()
            .any(|i| matches!(i, ImportIssue::ShortData { files: 1 })),
        "short file reported: {:?}",
        plan.issues
    );
}

#[test]
fn scan_missing_file_and_missing_fastresume_use_fallback() {
    let g = Guard::new();
    let backup = g.backup();
    let fallback = g.root.join("fallback-dl");
    std::fs::create_dir_all(&fallback).unwrap();

    let torrent = torrent_bytes(single_info("ghost.bin", 9));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    // No .fastresume on purpose.

    let entries = scan_backup_dir(&backup, &fallback.to_string_lossy()).unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(plan.save_path, fallback.to_string_lossy());
    assert!(plan.fast_resume.is_none());
    assert!(plan
        .issues
        .iter()
        .any(|i| matches!(i, ImportIssue::MissingFastResume)));
    assert!(plan
        .issues
        .iter()
        .any(|i| matches!(i, ImportIssue::MissingData { files: 1 })));
    assert_eq!(plan.content_root, fallback.join(plan.name.clone()));
}

#[test]
fn scan_filename_mismatch_flagged_but_planned() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("real.bin", 2));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, "not-the-infohash", &torrent);
    std::fs::write(data.join("real.bin"), b"ab").unwrap();

    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    assert_eq!(entries.len(), 1);
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(
        plan.info_hash, hash,
        "infohash comes from bytes, not filename"
    );
    assert!(plan
        .issues
        .iter()
        .any(|i| matches!(i, ImportIssue::InfohashFilenameMismatch { .. })));
}

#[test]
fn scan_mapped_files_warn() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("m.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    let fr = enc_dict(&[
        ("mapped_files", enc_list(&[enc_str_val("elsewhere.bin")])),
        ("save_path", enc_str_val(&data.to_string_lossy())),
    ]);
    std::fs::write(backup.join(format!("{hash}.fastresume")), fr).unwrap();
    std::fs::write(data.join("m.bin"), b"z").unwrap();

    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert!(plan
        .issues
        .iter()
        .any(|i| matches!(i, ImportIssue::MappedFilesUnsupported { count: 1 })));
    assert_eq!(
        plan.file_check.present_full, 1,
        "torrent paths still checked"
    );
}

#[test]
fn scan_corrupt_fastresume_falls_back() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("c.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    std::fs::write(backup.join(format!("{hash}.fastresume")), b"junk{{{").unwrap();

    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(plan.save_path, data.to_string_lossy());
    assert!(plan
        .issues
        .iter()
        .any(|i| matches!(i, ImportIssue::CorruptFastResume { .. })));
}

#[test]
fn scan_corrupt_torrent_is_per_item_error() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    std::fs::write(backup.join("broken.torrent"), b"this is not bencode").unwrap();
    let good = torrent_bytes(single_info("ok.bin", 1));
    let hash = infohash_of(&good);
    write_torrent_named(&backup, &hash, &good);
    std::fs::write(data.join("ok.bin"), b"q").unwrap();

    let mut entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    assert_eq!(entries.len(), 2);
    entries.sort_by(|a, b| a.torrent_path.cmp(&b.torrent_path));
    let broken = entries
        .iter()
        .find(|e| e.torrent_path.ends_with("broken.torrent"))
        .expect("broken entry present");
    assert!(
        broken.result.is_err(),
        "bad file is a per-item error, not a scan failure"
    );
    assert!(entries.iter().filter(|e| e.result.is_ok()).count() == 1);
}

#[test]
fn scan_empty_dir_and_sorted_order() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    assert!(scan_backup_dir(&backup, &data.to_string_lossy())
        .unwrap()
        .is_empty());

    for name in ["zeta", "alpha"] {
        let t = torrent_bytes(single_info(&format!("{name}.bin"), 1));
        // Filename stems differ from infohash on purpose; scan still sorts by path.
        write_torrent_named(&backup, name, &t);
    }
    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].torrent_path.ends_with("alpha.torrent"));
    assert!(entries[1].torrent_path.ends_with("zeta.torrent"));
}

#[test]
fn save_path_precedence_libtorrent_wins() {
    let bytes = enc_dict(&[
        ("qBt-savePath", enc_str_val("/tmp/qbt")),
        ("save_path", enc_str_val("/tmp/libtorrent")),
    ]);
    let fr = parse_fastresume(&bytes).unwrap();
    assert_eq!(
        fr.save_path, "/tmp/libtorrent",
        "libtorrent save_path wins over qBt-savePath"
    );
}

#[test]
fn save_path_precedence_holds_in_scan() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("p.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    let fr = enc_dict(&[
        ("qBt-savePath", enc_str_val("/tmp/should-lose")),
        ("save_path", enc_str_val(&data.to_string_lossy())),
    ]);
    std::fs::write(backup.join(format!("{hash}.fastresume")), fr).unwrap();
    std::fs::write(data.join("p.bin"), b"x").unwrap();

    let entries = scan_backup_dir(&backup, "/fallback").unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(plan.save_path, data.to_string_lossy());
}

#[test]
fn relative_save_path_rejected_uses_fallback() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    let torrent = torrent_bytes(single_info("r.bin", 1));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes("relative/qb/dl", false),
    )
    .unwrap();

    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    assert_eq!(
        plan.save_path,
        data.to_string_lossy(),
        "relative save_path falls back instead of resolving against CWD"
    );
    assert!(
        plan.issues
            .iter()
            .any(|i| matches!(i, ImportIssue::CorruptFastResume { .. })),
        "rejection reported: {:?}",
        plan.issues
    );
    assert!(
        plan.content_root.starts_with(&data),
        "content rooted under fallback, not CWD: {}",
        plan.content_root.display()
    );
}

#[test]
fn empty_file_ignored_for_layout_fallback() {
    let g = Guard::new();
    let backup = g.backup();
    let data = g.data();

    // A zero-length file present under the flat save root must not be
    // mistaken for downloaded data: the non-empty file is still missing, so
    // the engine layout must win instead of the flat root.
    let torrent = torrent_bytes(multi_info(
        "Show",
        &[(&["empty.nfo"], 0), (&["video.mkv"], 100)],
    ));
    let hash = infohash_of(&torrent);
    write_torrent_named(&backup, &hash, &torrent);
    std::fs::write(
        backup.join(format!("{hash}.fastresume")),
        fastresume_bytes(&data.to_string_lossy(), false),
    )
    .unwrap();
    std::fs::write(data.join("empty.nfo"), b"").unwrap();

    let entries = scan_backup_dir(&backup, &data.to_string_lossy()).unwrap();
    let plan = entries.into_iter().next().unwrap().result.unwrap();
    let engine_root = data.join(data_folder_name("Show", &hash));
    assert_eq!(
        plan.content_root, engine_root,
        "empty file must not steer root choice"
    );
    assert!(plan.engine_layout_ok);
    assert!(
        plan.issues
            .iter()
            .any(|i| matches!(i, ImportIssue::MissingData { files: 2 })),
        "absent files still reported: {:?}",
        plan.issues
    );
    assert!(
        !plan
            .issues
            .iter()
            .any(|i| matches!(i, ImportIssue::EngineLayoutMismatch { .. })),
        "empty flat file must not cause layout mismatch: {:?}",
        plan.issues
    );
}

#[test]
fn bencode_nesting_limit_rejected() {
    // 70 nested lists as the save_path value: past the 64-deep parser limit.
    let mut bytes = b"d9:save_path".to_vec();
    bytes.extend(std::iter::repeat_n(b'l', 70));
    bytes.extend(std::iter::repeat_n(b'e', 70));
    bytes.push(b'e');
    assert!(parse_fastresume(&bytes).is_err());
}

#[test]
fn bencode_length_overflow_rejected() {
    // Length prefix overflows usize when added to the read position.
    let bytes = format!("d9:save_path{}:e", usize::MAX).into_bytes();
    assert!(parse_fastresume(&bytes).is_err());
}

#[test]
fn bencode_trailing_bytes_rejected() {
    let mut bytes = enc_dict(&[("save_path", enc_str_val("/tmp/x"))]);
    bytes.extend_from_slice(b"trailing");
    assert!(parse_fastresume(&bytes).is_err());
}
