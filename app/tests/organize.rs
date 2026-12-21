use pixeltorrent::library::TemplateVars;
use pixeltorrent::organize::{
    is_cross_device_error, is_ignored_temp_name, organize_file, organize_path, pick_primary_video,
    ActualMode, OrganizeError, PostDownloadMode, VideoCandidate,
};
use std::path::{Path, PathBuf};

fn vars(ext: &str) -> TemplateVars {
    TemplateVars {
        series: Some("Series".to_owned()),
        season: Some(1),
        episode: Some(7),
        absolute_episode: None,
        title: None,
        resolution: None,
        source: None,
        group: None,
        ext: Some(ext.to_owned()),
    }
}

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-organize-{}-{}-{}",
        std::process::id(),
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn off_returns_none() {
    let dir = unique_dir("off");
    let src = dir.join("a.mkv");
    write_file(&src, b"data");
    let out = organize_file(
        &src,
        &dir.join("lib"),
        pixeltorrent::library::DEFAULT_TEMPLATE,
        &vars("mkv"),
        PostDownloadMode::Off,
    )
    .unwrap();
    assert!(out.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_copies_bytes_and_leaves_source() {
    let dir = unique_dir("copy");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"bytes123");
    let out = organize_path(
        &src,
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Copy,
    )
    .unwrap()
    .unwrap();
    assert_eq!(out.mode_used, ActualMode::Copy);
    assert!(!out.fell_back);
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"bytes123");
    assert_eq!(std::fs::read(&src).unwrap(), b"bytes123");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hardlink_links_and_leaves_source() {
    let dir = unique_dir("hardlink");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"linked");
    let out = organize_path(
        &src,
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Hardlink,
    )
    .unwrap()
    .unwrap();
    // Same volume: hardlink. Cross-volume temp setups fall back to copy.
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"linked");
    assert_eq!(std::fs::read(&src).unwrap(), b"linked");
    assert!(!out.fell_back || out.mode_used == ActualMode::Copy);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn collision_suffixes_and_leaves_original() {
    let dir = unique_dir("collision");
    let lib = dir.join("lib");
    write_file(&lib.join("S/a.mkv"), b"original");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"new");
    let out = organize_path(&src, &lib, Path::new("S/a.mkv"), ActualMode::Copy)
        .unwrap()
        .unwrap();
    assert_eq!(out.destination, lib.join("S/a (2).mkv"));
    assert_eq!(std::fs::read(lib.join("S/a.mkv")).unwrap(), b"original");
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hardlink_collision_suffixes() {
    let dir = unique_dir("hl-collision");
    let lib = dir.join("lib");
    write_file(&lib.join("S/a.mkv"), b"original");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"new");
    let out = organize_path(&src, &lib, Path::new("S/a.mkv"), ActualMode::Hardlink)
        .unwrap()
        .unwrap();
    assert_eq!(out.destination, lib.join("S/a (2).mkv"));
    assert_eq!(std::fs::read(lib.join("S/a.mkv")).unwrap(), b"original");
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn source_missing_and_not_a_file() {
    let dir = unique_dir("missing");
    let err = organize_path(
        &dir.join("nope.mkv"),
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Copy,
    )
    .unwrap_err();
    assert!(matches!(err, OrganizeError::SourceMissing(_)));
    std::fs::create_dir_all(dir.join("adir")).unwrap();
    let err = organize_path(
        &dir.join("adir"),
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Copy,
    )
    .unwrap_err();
    assert!(matches!(err, OrganizeError::NotAFile(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_source_and_destination_is_noop() {
    let dir = unique_dir("same");
    let lib = dir.join("lib");
    let same = lib.join("S/a.mkv");
    write_file(&same, b"same");
    let out = organize_path(&same, &lib, Path::new("S/a.mkv"), ActualMode::Copy).unwrap();
    assert!(out.is_none());
    assert_eq!(std::fs::read(&same).unwrap(), b"same");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pick_primary_video_largest_video_only() {
    assert!(pick_primary_video(&[]).is_none());
    let files = vec![
        VideoCandidate::new("readme.nfo", 10_000),
        VideoCandidate::new("clip.mkv.part", 50_000),
        VideoCandidate::new("extra.mkv.!qB", 60_000),
        VideoCandidate::new("small.MP4", 100),
        VideoCandidate::new("big.mkv", 2000),
        VideoCandidate::new("mid.avi", 500),
    ];
    let pick = pick_primary_video(&files).unwrap();
    assert_eq!(pick.relative_path, PathBuf::from("big.mkv"));
    assert!(is_ignored_temp_name(Path::new("clip.mkv.part")));
    // Case-insensitive extension match.
    let files = vec![VideoCandidate::new("a.MKV", 10)];
    assert_eq!(
        pick_primary_video(&files).unwrap().relative_path,
        PathBuf::from("a.MKV")
    );
}

#[test]
fn pick_primary_video_tie_is_deterministic() {
    let files = vec![
        VideoCandidate::new("b-longer-name.mkv", 100),
        VideoCandidate::new("a.mkv", 100),
    ];
    assert_eq!(
        pick_primary_video(&files).unwrap().relative_path,
        PathBuf::from("a.mkv")
    );
}

#[test]
fn organize_file_end_to_end_default_template() {
    let dir = unique_dir("e2e");
    let src = dir.join("dl/ep.mkv");
    write_file(&src, b"episode");
    let out = organize_file(
        &src,
        &dir.join("lib"),
        pixeltorrent::library::DEFAULT_TEMPLATE,
        &vars("mkv"),
        PostDownloadMode::Copy,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        out.destination,
        dir.join("lib/Series/Season 01/Series - S01E07.mkv")
    );
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"episode");
    // Source untouched (seeding continues).
    assert_eq!(std::fs::read(&src).unwrap(), b"episode");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn template_error_propagates() {
    let dir = unique_dir("bad-template");
    let src = dir.join("a.mkv");
    write_file(&src, b"x");
    let err = organize_file(
        &src,
        &dir.join("lib"),
        "{nope}.{ext}",
        &vars("mkv"),
        PostDownloadMode::Copy,
    )
    .unwrap_err();
    assert!(matches!(err, OrganizeError::Library(_)));
    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains("pixeltorrent-tmp"))
            {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn hardlink_same_volume_links_without_fallback() {
    let dir = unique_dir("hl-samevol");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"linked");
    let out = organize_path(
        &src,
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Hardlink,
    )
    .unwrap()
    .unwrap();
    assert_eq!(out.mode_used, ActualMode::Hardlink);
    assert!(!out.fell_back);
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"linked");
    assert_eq!(std::fs::read(&src).unwrap(), b"linked");
    assert!(temp_leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_device_predicate_only_matches_cross_device() {
    use std::io::{Error, ErrorKind};
    assert!(is_cross_device_error(&Error::new(
        ErrorKind::CrossesDevices,
        "exdev"
    )));
    #[cfg(windows)]
    assert!(is_cross_device_error(&Error::from_raw_os_error(17)));
    #[cfg(not(windows))]
    {
        assert!(!is_cross_device_error(&Error::from_raw_os_error(17)));
        assert!(is_cross_device_error(&Error::from_raw_os_error(18)));
    }
    assert!(!is_cross_device_error(&Error::new(
        ErrorKind::PermissionDenied,
        "denied"
    )));
    assert!(!is_cross_device_error(&Error::new(
        ErrorKind::NotFound,
        "missing"
    )));
    assert!(!is_cross_device_error(&Error::other("other")));
}

#[test]
fn copy_leaves_no_temp_files() {
    let dir = unique_dir("copy-clean");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"bytes123");
    let out = organize_path(
        &src,
        &dir.join("lib"),
        Path::new("S/a.mkv"),
        ActualMode::Copy,
    )
    .unwrap()
    .unwrap();
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"bytes123");
    assert!(temp_leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_collision_cleans_temp_and_keeps_original() {
    let dir = unique_dir("copy-collide-clean");
    let lib = dir.join("lib");
    write_file(&lib.join("S/a.mkv"), b"original");
    let src = dir.join("src/a.mkv");
    write_file(&src, b"new");
    let out = organize_path(&src, &lib, Path::new("S/a.mkv"), ActualMode::Copy)
        .unwrap()
        .unwrap();
    assert_eq!(out.destination, lib.join("S/a (2).mkv"));
    assert_eq!(std::fs::read(lib.join("S/a.mkv")).unwrap(), b"original");
    assert_eq!(std::fs::read(&out.destination).unwrap(), b"new");
    assert!(temp_leftovers(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
