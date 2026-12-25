//! What the command palette finds, and why an action cannot run.

use pixeltorrent::palette::{search, Context, Entry};
use pixeltorrent::settings_search::Desktop;

const DESKTOP: Desktop = Desktop {
    tray: true,
    registration: true,
};

fn find(query: &str, ctx: &Context) -> Vec<Entry> {
    search(query, ctx, DESKTOP)
}

fn reason(id: &str, ctx: &Context) -> String {
    find("", ctx)
        .into_iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("no {id}"))
        .reason
}

#[test]
fn unavailable_actions_say_why() {
    let mut ctx = Context::default();
    assert_eq!(reason("pause", &ctx), "Select a torrent first");
    assert_eq!(reason("select-all", &ctx), "No torrents yet");
    assert_eq!(reason("lock", &ctx), "Turn on App lock in Settings first");
    ctx.selected = 2;
    assert_eq!(reason("open-files", &ctx), "Select just one torrent");
    assert_eq!(reason("resume", &ctx), "Not paused");
    assert_eq!(reason("pause", &ctx), "");
    ctx.selected = 1;
    assert_eq!(reason("move-up", &ctx), "Sort by Queue first");
    ctx.queue_order = true;
    assert_eq!(reason("move-up", &ctx), "");
}

#[test]
fn with_nothing_typed_what_can_run_comes_first() {
    let entries = find("", &Context::default());
    let first_blocked = entries.iter().position(|e| !e.reason.is_empty()).unwrap();
    assert!(entries[first_blocked..]
        .iter()
        .all(|e| !e.reason.is_empty()));
    assert!(!entries.iter().any(|e| e.id.starts_with("setting:")));
}

#[test]
fn typing_finds_actions_settings_and_saved_items() {
    let ctx = Context {
        saved_filters: vec!["Big anime".into()],
        column_presets: vec!["Narrow".into()],
        compact: true,
        ..Context::default()
    };
    assert_eq!(find("speed graph", &ctx)[0].id, "graph");
    assert_eq!(find("anime", &ctx)[0].id, "filter:Big anime");
    assert_eq!(find("narrow", &ctx)[0].id, "columns:Narrow");
    assert!(find("proxy", &ctx)
        .iter()
        .any(|e| e.id == "setting:1:proxy"));
    assert!(find("zzzz", &ctx).is_empty());
}
