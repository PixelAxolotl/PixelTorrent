use pixeltorrent::screenshot;

const UI: &str = include_str!("../ui/main.slint");

#[test]
fn every_tab_section_and_view_in_the_ui_is_captured() {
    let screens = screenshot::plan(UI);
    // Five main tabs, five torrent detail tabs, five feed views plus the
    // RSS Downloader, and every settings section.
    assert!(screens.iter().filter(|s| s.active_tab == 0).count() >= 6);
    assert!(screens.iter().any(|s| s.active_tab == 2));
    assert!(screens.iter().any(|s| s.active_tab == 4));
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

/// The Add window and the Backup and Restore buttons are screens of their own.
#[test]
fn the_add_window_and_the_backup_buttons_are_captured() {
    let screens = screenshot::plan(UI);
    assert!(screens.iter().any(|s| s.add_window));
    let backup = screens
        .iter()
        .find(|s| s.settings_section == Some(screenshot::BACKUP_JUMP));
    assert!(backup.is_some_and(|s| s.file.ends_with("backup-and-restore")));
    // The page knows how to scroll there.
    assert!(UI.contains("backup-head :="));
    assert!(UI.contains("n == 100 ?"));
}

#[test]
fn details_are_skipped_only_when_no_torrent_is_available() {
    let screens = screenshot::plan(UI);
    let details = screens.iter().filter(|s| s.detail_tab.is_some()).count();
    assert!(details >= 5);
    let (kept, skipped) = screenshot::plan_for(&screens, false);
    assert_eq!(skipped, details);
    assert!(kept.iter().all(|s| s.detail_tab.is_none()));
    assert_eq!(kept.len(), screens.len() - details);
    let (all, none) = screenshot::plan_for(&screens, true);
    assert_eq!(all, screens);
    assert_eq!(none, 0);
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

/// Closing a popup destroys its conditional and repeated entries, and Slint
/// then skips the rest of their handler without a word.
#[test]
fn a_menu_entry_that_goes_with_its_popup_closes_it_last() {
    let mut found = 0;
    for (at, _) in UI.match_indices(": MenuEntry {") {
        let line = UI[..at].rsplit('\n').next().unwrap().trim();
        if !line.starts_with("if ") && !line.starts_with("for ") {
            continue;
        }
        found += 1;
        let mut depth = 0;
        let end = UI[at..].find(|c| {
            depth += i32::from(c == '{') - i32::from(c == '}');
            c == '}' && depth == 0
        });
        let entry = &UI[at..at + end.expect("a closing brace")];
        let after_close = entry.split_once(".close()").map_or("", |(_, rest)| rest);
        assert!(!after_close.contains("root."), "{line}{entry}");
    }
    assert!(found >= 7, "only {found} entries found");
}

/// Without a name and an action a screen reader finds an empty button.
#[test]
fn a_menu_entry_can_be_read_and_pressed_without_a_mouse() {
    let start = UI.find("component MenuEntry inherits").unwrap();
    let entry = &UI[start..start + UI[start..].find("\n}").unwrap()];
    assert!(entry.contains("accessible-role: AccessibleRole.button;"));
    assert!(entry.contains("accessible-label: root.label;"));
    assert!(entry.contains("accessible-enabled: root.enabled;"));
    assert!(
        entry.contains("accessible-action-default => { if (root.enabled) { root.clicked(); } }")
    );
}
