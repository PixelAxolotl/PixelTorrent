//! Free space per drive after the unfinished downloads.

use pixeltorrent::disk_forecast::{
    allocated, forecast, volume, Level, NeedFile, Remaining, SpaceNeed, Volume,
};
use std::path::{Path, PathBuf};

const GB: u64 = 1024 * 1024 * 1024;

fn need(name: &str, dir: &str, remaining: Remaining) -> SpaceNeed {
    SpaceNeed {
        name: name.to_owned(),
        dir: PathBuf::from(dir),
        remaining,
    }
}

/// `/a...` is on drive A, `/b...` on drive B, anything else cannot be read.
fn drives(path: &Path) -> Option<Volume> {
    let (label, free) = match path.to_str()?.get(..2)? {
        "/a" => ("A:", 100 * GB),
        "/b" => ("B:", 10 * GB),
        _ => return None,
    };
    Some(Volume {
        key: label.to_owned(),
        label: label.to_owned(),
        free,
    })
}

#[test]
fn downloads_are_added_up_per_drive() {
    let needs = [
        need("one", "/a/one", Remaining::Bytes(30 * GB)),
        need("two", "/a/two", Remaining::Bytes(5 * GB)),
        need("three", "/b/three", Remaining::Bytes(12 * GB)),
        need("magnet", "/a/magnet", Remaining::Unknown),
    ];
    let rows = forecast(&needs, Path::new("/a"), &mut drives);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].label.as_str(), rows[0].needed), ("A:", 35 * GB));
    assert_eq!(rows[0].unknown, ["magnet"]);
    assert_eq!(rows[0].left(), Some(65 * GB as i64));
    assert_eq!(rows[0].level(2 * GB), Level::Enough);
    assert_eq!(rows[1].left(), Some(-2 * GB as i64));
    assert_eq!(rows[1].level(0), Level::Short(2 * GB));
}

#[test]
fn ending_below_the_pause_limit_is_told_apart_from_enough() {
    let needs = [need("x", "/b", Remaining::Bytes(9 * GB))];
    let rows = forecast(&needs, Path::new("/b"), &mut drives);
    assert_eq!(rows[0].level(2 * GB), Level::Low(GB));
    assert_eq!(rows[0].level(0), Level::Enough);
}

#[test]
fn the_save_drive_is_listed_without_downloads_and_an_unread_one_is_not_guessed() {
    let rows = forecast(&[], Path::new("/a"), &mut drives);
    assert_eq!((rows.len(), rows[0].needed), (1, 0));

    let needs = [need("x", "/gone/x", Remaining::Bytes(GB))];
    let rows = forecast(&needs, Path::new("/a"), &mut drives);
    assert_eq!(rows[1].label, "/gone/x");
    assert_eq!(rows[1].left(), None);
    assert_eq!(rows[1].level(2 * GB), Level::Enough);
}

#[test]
fn space_a_file_already_takes_is_not_needed_again() {
    let dir = std::env::temp_dir().join(format!("pixeltorrent-forecast-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let whole = dir.join("whole");
    std::fs::write(&whole, vec![7u8; 1 << 20]).unwrap();
    assert!(allocated(&whole) >= 1 << 20);
    assert_eq!(allocated(&dir.join("absent")), 0);

    let file = |path: PathBuf, have: u64| NeedFile {
        path,
        len: 1 << 20,
        have,
    };
    let files = vec![
        // Written but not checked yet, absent, and absent but counted as here.
        file(whole, 0),
        file(dir.join("absent"), 0),
        file(dir.join("absent"), 1 << 19),
    ];
    let needs = [need("x", "/a", Remaining::Files(files))];
    let rows = forecast(&needs, Path::new("/a"), &mut drives);
    assert_eq!(rows[0].needed, (1 << 20) + (1 << 19));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_folder_not_made_yet_is_on_the_drive_of_its_parent() {
    let temp = std::env::temp_dir();
    let here = volume(&temp).unwrap();
    let below = volume(&temp.join("not/made/yet")).unwrap();
    assert_eq!(here.key, below.key);
    assert!(here.free > 0 && !here.label.is_empty());
}

#[cfg(windows)]
#[test]
fn folders_on_one_unread_drive_share_a_row() {
    let needs = [
        need("one", r"E:\films", Remaining::Bytes(GB)),
        need("two", r"e:\shows", Remaining::Bytes(GB)),
    ];
    let rows = forecast(&needs, Path::new("/a"), &mut drives);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[1].label.as_str(), rows[1].needed), ("E:", 2 * GB));
}
