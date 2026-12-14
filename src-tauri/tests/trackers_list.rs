use pixeltorrent::trackers::{DEFAULT_TRACKER_LIST_URL, needs_update, parse_tracker_list};

#[test]
fn default_url_points_at_ngosang_best_list() {
    assert!(DEFAULT_TRACKER_LIST_URL.contains("ngosang/trackerslist"));
    assert!(DEFAULT_TRACKER_LIST_URL.contains("trackers_best.txt"));
}

#[test]
fn parse_keeps_valid_trims_skips_comments_and_blanks() {
    let input = b"\n# a comment\n  udp://tracker.opentrackr.org:1337/announce  \n\nhttp://example.com/announce\nnot a url\n";
    let out = parse_tracker_list(input);
    assert_eq!(
        out,
        vec![
            "udp://tracker.opentrackr.org:1337/announce",
            "http://example.com/announce",
        ]
    );
}

#[test]
fn parse_dedupes_repeat_lines() {
    let input = b"udp://a.example:1337/announce\nudp://a.example:1337/announce\n";
    assert_eq!(parse_tracker_list(input), vec!["udp://a.example:1337/announce"]);
}

#[test]
fn parse_empty_input_gives_empty_list() {
    assert!(parse_tracker_list(b"# only a comment\n\n").is_empty());
}

#[test]
fn needs_update_after_24h() {
    assert!(needs_update(0, 86_401));
    assert!(needs_update(1000, 1000 + 86_400));
    assert!(!needs_update(1000, 1000 + 86_399));
}
