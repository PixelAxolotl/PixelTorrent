use pixeltorrent::settings_search::{search, section_name, Desktop, SETTINGS};
use std::collections::BTreeSet;

const UI: &str = include_str!("../ui/main.slint");

const ALL: Desktop = Desktop {
    tray: true,
    registration: true,
};

fn keys(query: &str) -> Vec<&'static str> {
    search(query, ALL).iter().map(|s| s.key).collect()
}

#[test]
fn every_entry_has_one_mark_on_the_page_and_the_other_way_round() {
    let marks: Vec<&str> = UI
        .split("FindMark { key: \"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect();
    let in_ui: BTreeSet<&str> = marks.iter().copied().collect();
    let listed: BTreeSet<&str> = SETTINGS.iter().map(|s| s.key).collect();
    assert_eq!(in_ui.len(), marks.len(), "a key is marked twice");
    assert_eq!(listed.len(), SETTINGS.len(), "a key is listed twice");
    assert_eq!(in_ui, listed);
}

#[test]
fn every_entry_names_the_section_its_mark_is_in() {
    for setting in SETTINGS {
        let mark = UI
            .find(&format!("FindMark {{ key: \"{}\"", setting.key))
            .unwrap();
        // The last `sec-N :=` above the mark is the section it belongs to.
        let above = &UI[..mark];
        let at = above.rfind(" := VerticalLayout {").unwrap();
        let section = above[..at].rsplit("sec-").next().unwrap();
        assert_eq!(section, setting.section.to_string(), "{}", setting.key);
        assert!(!section_name(setting.section).is_empty());
    }
}

#[test]
fn every_word_must_match_and_case_does_not_matter() {
    assert_eq!(keys("UPLOAD reduced"), ["alt-up-cap"]);
    assert!(keys("upload zebra").is_empty());
    assert!(keys("   ").is_empty());
}

#[test]
fn other_words_and_section_names_find_settings() {
    assert_eq!(keys("dark"), ["theme"]);
    assert!(keys("kill switch").contains(&"vpn-only"));
    assert!(keys("seeding").contains(&"seed-time"));
}

#[test]
fn title_matches_come_first() {
    let found = keys("proxy");
    assert_eq!(found[..2], ["proxy", "proxy-all"]);
}

#[test]
fn controls_this_desktop_lacks_are_not_offered() {
    let bare = Desktop {
        tray: false,
        registration: false,
    };
    assert!(keys("tray").contains(&"to-tray"));
    assert!(search("tray", bare).iter().all(|s| s.key != "to-tray"));
    assert!(search("magnet", bare)
        .iter()
        .all(|s| s.key != "default-handler"));
}
