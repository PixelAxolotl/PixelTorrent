use pixeltorrent::instance::{parse_args, LaunchItem};
use std::path::PathBuf;

#[test]
fn non_ascii_torrent_paths_do_not_break_argument_parsing() {
    let path = "/tmp/日本語ダウンロード/Show S01E01.torrent";
    let parsed = parse_args([path]);
    assert_eq!(
        parsed.items,
        vec![LaunchItem::TorrentFile(PathBuf::from(path))]
    );
}

#[test]
#[cfg(unix)]
fn file_urls_from_desktop_entries_decode_encoded_spaces() {
    let parsed = parse_args([
        "file:///tmp/My%20Show/Season%2001/episode.torrent",
        "file:///tmp/notes%20readme.txt",
        "file:///tmp/Another%20Show.TORRENT",
    ]);
    assert_eq!(
        parsed.items,
        vec![
            LaunchItem::TorrentFile(PathBuf::from("/tmp/My Show/Season 01/episode.torrent")),
            LaunchItem::TorrentFile(PathBuf::from("/tmp/Another Show.TORRENT")),
        ]
    );
}
