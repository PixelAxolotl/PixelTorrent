mod common;

use common::{engine_with, fresh_dir, make_torrent, Fake};
use pixeltorrent::engine::{AddOptions, Engine};
use pixeltorrent::peersession::{list_files_from_bytes, ListedFile};
use std::sync::{Arc, Mutex};

fn multi_file_torrent() -> Vec<u8> {
    let mut bytes = b"d8:announce0:4:infod5:filesld6:lengthi10e4:pathl5:a.txteed6:lengthi20e4:pathl5:b.txteee4:name4:mult12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    bytes
}

#[test]
fn lists_each_file_with_index_path_and_length() {
    let files = list_files_from_bytes(&multi_file_torrent()).unwrap();
    assert_eq!(
        files,
        vec![
            ListedFile {
                index: 0,
                path: "a.txt".to_owned(),
                len: 10,
            },
            ListedFile {
                index: 1,
                path: "b.txt".to_owned(),
                len: 20,
            },
        ]
    );
}

#[test]
fn single_file_torrent_lists_one_entry() {
    let mut bytes =
        b"d8:announce0:4:infod6:lengthi1e4:name5:x.txt12:piece lengthi16384e6:pieces20:".to_vec();
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(b"ee");
    let files = list_files_from_bytes(&bytes).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "x.txt");
}

#[test]
fn garbage_bytes_rejected() {
    assert!(list_files_from_bytes(b"d3:foo3:bare").is_err());
}

#[test]
fn only_padding_files_count_as_padding() {
    use pixeltorrent::peersession::is_padding_path;
    assert!(is_padding_path(".pad/1234"));
    assert!(is_padding_path(".pad\\1234"));
    assert!(!is_padding_path(".pad/notes.txt"));
    assert!(!is_padding_path("Show/.pad/1234"));
    assert!(!is_padding_path(".pad"));
}

fn ticked(engine: &Engine<Fake>) -> Vec<bool> {
    let files = engine.file_details("aa").unwrap();
    files.iter().map(|f| f.included).collect()
}

/// Added paused to look at the files first, and the app was restarted since.
#[test]
fn a_file_of_a_torrent_that_is_not_open_can_be_unticked() {
    let dir = fresh_dir("picker");
    let content = dir.join("Show");
    std::fs::create_dir_all(&content).unwrap();
    for name in ["a.mkv", "b.mkv", "c.mkv"] {
        std::fs::write(content.join(name), vec![7; 20_000]).unwrap();
    }
    let torrent = Arc::new(Mutex::new(Some(make_torrent(&content))));
    let start = || {
        let mut engine = engine_with(
            &dir.join("data"),
            Fake::with_torrent(torrent.clone(), Vec::new()),
            5,
        );
        engine.load_resumes().unwrap();
        engine
    };
    let mut engine = start();
    let paused = AddOptions {
        paused: true,
        ..Default::default()
    };
    let to = dir.join("dl").to_string_lossy().into_owned();
    engine
        .add_with_options("aa".into(), "Show".into(), to, paused)
        .unwrap();
    engine.save_all().unwrap();

    let mut engine = start();
    assert_eq!(ticked(&engine), [true, true, true]);
    engine.set_file_enabled("aa", 1, false).unwrap();
    assert_eq!(ticked(&engine), [true, false, true]);
    assert_eq!(ticked(&start()), [true, false, true], "after a restart");
    let _ = std::fs::remove_dir_all(&dir);
}
