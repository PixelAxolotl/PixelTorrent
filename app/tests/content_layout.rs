use pixeltorrent::engine::{content_dir, folder_for_layout, is_flat_layout};
use pixeltorrent::store::{ContentLayout, UiPrefs};
use serde_json::json;

#[test]
fn folder_mapping_per_mode() {
    // Original keeps the torrent's own structure: empty marker means the
    // backend saves multi-file roots and single files directly.
    assert_eq!(folder_for_layout(ContentLayout::Original, "Name", "ab"), "");
    assert_eq!(content_dir("/save", ""), "/save");
    // Subfolder wraps everything in a torrent-named folder.
    let sub = folder_for_layout(ContentLayout::Subfolder, "My Show!", "ab12");
    assert!(!sub.is_empty() && sub != ".");
    let joined = std::path::Path::new("/save")
        .join(&sub)
        .to_string_lossy()
        .into_owned();
    assert_eq!(content_dir("/save", &sub), joined);
    // NoSubfolder targets the save dir itself.
    assert_eq!(
        folder_for_layout(ContentLayout::NoSubfolder, "Name", "ab"),
        "."
    );
    assert_eq!(content_dir("/save", "."), "/save");
}

#[test]
fn flat_delete_classification_per_mode() {
    // NoSubfolder always counts as flat (content shares the save root).
    assert!(is_flat_layout(ContentLayout::NoSubfolder, ".", Some(1)));
    assert!(is_flat_layout(ContentLayout::NoSubfolder, ".", Some(12)));
    // Subfolder never is.
    assert!(!is_flat_layout(ContentLayout::Subfolder, "Name", Some(1)));
    assert!(!is_flat_layout(ContentLayout::Subfolder, "Name", Some(12)));
    // Original is flat only for single-file torrents.
    assert!(is_flat_layout(ContentLayout::Original, "", Some(1)));
    assert!(!is_flat_layout(ContentLayout::Original, "", Some(12)));
    // Unknown file counts fall back to the folder marker.
    assert!(is_flat_layout(ContentLayout::Original, "", None));
    assert!(!is_flat_layout(ContentLayout::Original, "Root", None));
}

#[test]
fn settings_migrate_legacy_bool_and_default_subfolder() {
    // No key at all: current default keeps old behavior (subfolder).
    let prefs: UiPrefs = serde_json::from_value(json!({})).unwrap();
    assert_eq!(prefs.layout(), ContentLayout::Subfolder);

    // Explicit layouts survive a round trip.
    for layout in [
        ContentLayout::Original,
        ContentLayout::Subfolder,
        ContentLayout::NoSubfolder,
    ] {
        let mut prefs = UiPrefs::default();
        prefs.set_layout(layout);
        let back: UiPrefs = serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(back.layout(), layout);
    }

    // Old files only have the bool: false means flat, true (or missing)
    // means subfolder.
    let flat: UiPrefs = serde_json::from_value(json!({ "save_in_folder": false })).unwrap();
    assert_eq!(flat.layout(), ContentLayout::NoSubfolder);
    let wrapped: UiPrefs = serde_json::from_value(json!({ "save_in_folder": true })).unwrap();
    assert_eq!(wrapped.layout(), ContentLayout::Subfolder);

    // The legacy bool stays in sync so old readers still see the default.
    let mut prefs = UiPrefs::default();
    prefs.set_layout(ContentLayout::NoSubfolder);
    assert!(!prefs.save_in_folder);
    prefs.set_layout(ContentLayout::Subfolder);
    assert!(prefs.save_in_folder);
}
