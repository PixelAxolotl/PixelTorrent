#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::logging;
use pixeltorrent::store::{Settings, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-logging-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

#[test]
fn logger_writes_info_and_redacted_error_context() {
    let dir = fresh_dir();
    let log_path = logging::init(&dir).unwrap();
    assert_eq!(log_path, logging::log_path(&dir));
    assert!(log_path.starts_with(&dir));

    log::info!(target: "pixeltorrent::test", "PixelTorrent test starting");
    log::error!(
        target: "pixeltorrent::test",
        "fetch https://user:secret@tracker.example:443/announce?passkey=abc failed"
    );

    let store = Store::open(&dir).unwrap();
    let settings = Settings::default();
    store.save_settings(&settings).unwrap();
    store.save_settings(&settings).unwrap();
    std::fs::write(dir.join("settings.json"), b"{not json").unwrap();
    let (_, notice) = store.load_settings_recover().unwrap();
    assert!(notice.is_some());

    log::logger().flush();
    let contents = std::fs::read_to_string(&log_path).unwrap();
    assert!(contents.contains("INFO"));
    assert!(contents.contains("PixelTorrent test starting"));
    assert!(contents.contains("ERROR"));
    assert!(contents.contains("https://tracker.example:443/<redacted>"));
    assert!(!contents.contains("passkey"));
    assert!(!contents.contains("secret"));
    assert!(contents.contains("settings.json"));
    assert!(contents.contains("corrupt"));
    assert!(contents.contains("restored"));
}
