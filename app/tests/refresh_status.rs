//! What the status line reads after a feed poll.

use pixeltorrent::commands::{RefreshStatus, REFRESHING_FEEDS};

fn lines(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|t| (*t).to_owned()).collect()
}

fn updated() -> Option<String> {
    Some("Feeds updated".to_owned())
}

#[test]
fn only_the_poll_that_was_asked_for_ends_the_waiting_text() {
    let mut status = RefreshStatus::default();
    let first = status.ask();
    let second = status.ask();
    // A poll already running, and the one for the earlier click.
    for request in [None, Some(first)] {
        let got = status.after_poll(REFRESHING_FEEDS, request, updated(), lines(&[]), lines(&[]));
        assert_eq!(got, None);
        let got = status.after_poll(
            REFRESHING_FEEDS,
            request,
            updated(),
            lines(&["feed a: timed out"]),
            lines(&[]),
        );
        assert_eq!(got, None);
    }
    let got = status.after_poll(
        REFRESHING_FEEDS,
        Some(second),
        updated(),
        lines(&["feed a: timed out"]),
        lines(&[]),
    );
    assert_eq!(got.as_deref(), Some("Feeds updated | feed a: timed out"));
}

#[test]
fn a_poll_does_not_overwrite_a_newer_message() {
    let mut status = RefreshStatus::default();
    let asked = status.ask();
    for request in [None, Some(asked)] {
        let got = status.after_poll(
            "Settings saved",
            request,
            updated(),
            lines(&["feed a: timed out"]),
            lines(&[]),
        );
        assert_eq!(got, None);
    }
}

#[test]
fn background_errors_show_on_a_free_line_and_replace_their_own() {
    let mut status = RefreshStatus::default();
    let got = status.after_poll("", None, updated(), lines(&["feed a: down"]), lines(&[]));
    assert_eq!(got.as_deref(), Some("feed a: down"));
    let got = status.after_poll(
        "feed a: down",
        None,
        updated(),
        lines(&["feed b: down"]),
        lines(&[]),
    );
    assert_eq!(got.as_deref(), Some("feed b: down"));
}

#[test]
fn other_notices_are_shown_as_before() {
    let mut status = RefreshStatus::default();
    let got = status.after_poll(
        "Settings saved",
        None,
        None,
        lines(&[]),
        lines(&["moved x"]),
    );
    assert_eq!(got.as_deref(), Some("moved x"));
    // Feed errors stay in the log beside them.
    let got = status.after_poll(
        "Settings saved",
        None,
        updated(),
        lines(&["feed a: down"]),
        lines(&["moved y"]),
    );
    assert_eq!(got.as_deref(), Some("moved y"));
}
