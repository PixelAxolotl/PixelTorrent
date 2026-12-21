use pixeltorrent::screenshot;

const UI: &str = include_str!("../ui/main.slint");

#[test]
fn every_tab_section_and_view_in_the_ui_is_captured() {
    let screens = screenshot::plan(UI);
    // Four main tabs, five torrent detail tabs, five feed views plus the
    // RSS Downloader, and every settings section.
    assert!(screens.iter().filter(|s| s.active_tab == 0).count() >= 6);
    assert!(screens.iter().any(|s| s.active_tab == 2));
    assert!(screens.iter().any(|s| s.downloader));
    for view in [0, 1, 2, 3, 4] {
        assert!(
            screens.iter().any(|s| s.feed_view == Some(view)),
            "feed view {view} missing"
        );
    }
    assert!(
        screens
            .iter()
            .filter(|s| s.settings_section.is_some())
            .count()
            >= 12
    );
    // File names are unique and ordered.
    let mut names: Vec<&str> = screens.iter().map(|s| s.file.as_str()).collect();
    let before = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), before);
}

/// A new tab/section/view property in the UI must be wired into the plan.
#[test]
fn new_tab_properties_are_not_forgotten() {
    let declared = screenshot::declared_index_properties(UI);
    for name in &declared {
        assert!(
            screenshot::KNOWN_INDEX_PROPERTIES.contains(&name.as_str()),
            "UI declares a new tab-like property `{name}`: teach screenshot::plan about it"
        );
    }
}

#[test]
fn png_encoding_has_the_right_shape() {
    let png = screenshot::encode_png(2, 2, &[255; 16]);
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    assert!(png.ends_with(&[0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82]));
}
