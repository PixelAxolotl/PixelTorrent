//! Feed list import and export (PT-30).
use pixeltorrent::commands;
use pixeltorrent::opml::{self, ImportStatus, OpmlError};
use pixeltorrent::store::Store;

const FILE: &str = r#"<?xml version="1.0"?>
<opml version="1.0"><head><title>x</title></head><body>
  <outline text="Folder">
    <outline type="rss" text="Kept &amp; Co" xmlUrl="https://a.test/rss?x=1&amp;y=2"/>
    <outline type="rss" title="Again" xmlUrl="https://a.test/rss?x=1&amp;y=2"></outline>
  </outline>
  <outline text="Mine" xmlUrl="https://b.test/rss"/>
  <outline text="Bad" xmlUrl="file:///etc/passwd"/>
</body></opml>"#;

fn store(name: &str) -> Store {
    let dir = std::env::temp_dir().join(format!("pixeltorrent-opml-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Store::open(&dir).unwrap()
}

#[test]
fn preview_marks_duplicates_and_invalid_and_import_adds_the_rest() {
    let store = store("import");
    commands::add_feed_subscription(&store, "https://b.test/rss", "").unwrap();
    let rows = opml::preview(FILE, &store.load_feeds().unwrap()).unwrap();
    let states: Vec<_> = rows.iter().map(|r| r.status).collect();
    assert_eq!(
        states,
        [
            ImportStatus::New,
            ImportStatus::Repeated,
            ImportStatus::Subscribed,
            ImportStatus::Invalid
        ]
    );
    assert_eq!(rows[0].name, "Kept & Co");
    assert_eq!(opml::import(&store, &rows).unwrap(), 1);
    assert_eq!(opml::import(&store, &rows).unwrap(), 0);
    let feeds = store.load_feeds().unwrap();
    assert_eq!(feeds.len(), 2);
    assert!(feeds
        .iter()
        .any(|f| f.url == "https://a.test/rss?x=1&y=2" && f.name == "Kept & Co"));
}

#[test]
fn export_reads_back() {
    let store = store("export");
    commands::add_feed_subscription(&store, "https://a.test/rss?x=1&y=2", "A <\"quoted\"> & b")
        .unwrap();
    commands::add_feed_subscription(&store, "https://b.test/rss", "").unwrap();
    let text = opml::export(&store.load_feeds().unwrap());
    let rows = opml::preview(&text, &[]).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .any(|r| r.name == "A <\"quoted\"> & b" && r.url.ends_with("x=1&y=2")));
    assert!(rows.iter().any(|r| r.name == "b.test"));
}

#[test]
fn other_files_are_refused() {
    assert_eq!(opml::preview("<rss></rss>", &[]), Err(OpmlError::NotOpml));
    assert_eq!(opml::preview("hello", &[]), Err(OpmlError::NotOpml));
    assert!(matches!(
        opml::preview("<opml><body>", &[]),
        Err(OpmlError::Malformed(_))
    ));
    let huge = " ".repeat(opml::MAX_BYTES as usize + 1);
    assert_eq!(opml::preview(&huge, &[]), Err(OpmlError::TooLarge));
}

#[test]
fn private_addresses_are_flagged() {
    for private in [
        "https://me:pw@a.test/rss",
        "https://a.test/rss?passkey=abc",
        "https://a.test/rss?k=0123456789abcdef0123",
        "https://a.test/feed/9f8e7d6c5b4a39281706/rss",
    ] {
        assert!(opml::may_be_private(private), "{private}");
    }
    for public in [
        "https://a.test/?page=rss&q=frieren&c=1_2",
        "https://a.test/releases/subsplease-1080p/rss",
    ] {
        assert!(!opml::may_be_private(public), "{public}");
    }
}
