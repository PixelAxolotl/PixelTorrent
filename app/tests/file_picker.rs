use pixeltorrent::peersession::{list_files_from_bytes, ListedFile};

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
